use super::*;
use crate::engine::{Engine, EngineEvent};

fn argv(req: &SendRequest) -> Vec<String> {
    CodexEngine
        .build_command(req, "fake-bin")
        .unwrap()
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect()
}

fn base_req() -> SendRequest {
    SendRequest {
        workspace: std::path::PathBuf::from("/tmp"),
        prompt: "hi".into(),
        model: Some("gpt-6-astra".into()),
        permission: Some("auto".into()),
        ..Default::default()
    }
}

fn channel_command(provider: &Value, req: &SendRequest) -> tokio::process::Command {
    let mut built = CodexEngine.build_command(req, "fake-bin").unwrap();
    let env = crate::provider_files::channel_env("codex", provider).unwrap();
    built.command.envs(&env);
    apply_channel(&mut built.command, provider, &env, req).unwrap();
    built.command
}

fn overrides(command: &tokio::process::Command) -> toml::Table {
    let args: Vec<_> = command
        .as_std()
        .get_args()
        .map(|s| s.to_string_lossy())
        .collect();
    let mut result = toml::Table::new();
    for pair in args.windows(2) {
        if pair[0] == "-c" {
            result.extend(toml::from_str::<toml::Table>(&pair[1]).unwrap());
        }
    }
    result
}

#[test]
fn computer_use_mounts_the_local_driver_through_config_overrides() {
    let mut req = base_req();
    req.computer_use = Some(true);
    let built = CodexEngine.host_command(&req, "fake-bin").unwrap();
    let args: Vec<String> = built
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    // Each `-c` value is parsed as TOML here, which is also the contract
    // codex itself enforces: an unparsable override is not a literal.
    // They are read one by one because every one of them roots at
    // `mcp_servers` — merging them into a single table would overwrite.
    let tables: Vec<toml::Table> = args
        .windows(2)
        .filter(|pair| pair[0] == "-c")
        .map(|pair| {
            toml::from_str::<toml::Table>(&pair[1]).unwrap_or_else(|e| panic!("{}: {e}", pair[1]))
        })
        .collect();
    let mounted = |key: &str| -> Option<&toml::Value> {
        tables.iter().find_map(|table| {
            table
                .get("mcp_servers")?
                .get(crate::computer_use::MCP_SERVER_NAME)?
                .get(key)
        })
    };
    let command = mounted("command")
        .and_then(toml::Value::as_str)
        .unwrap_or_else(|| panic!("driver not mounted: {args:?}"));
    // The driver is the separate helper binary, never this executable.
    assert_eq!(
        std::path::Path::new(command)
            .file_stem()
            .and_then(|s| s.to_str()),
        Some(crate::computer_use::HELPER_BIN)
    );
    assert_eq!(
        mounted("args").and_then(toml::Value::as_array),
        Some(&Vec::new())
    );
    // `-c` is a top-level option: the app-server subcommand has to come
    // after every override.
    let subcommand = args
        .iter()
        .position(|a| a == "app-server")
        .unwrap_or_else(|| panic!("{args:?}"));
    let last_override = args
        .iter()
        .rposition(|a| a.starts_with("mcp_servers."))
        .unwrap_or_else(|| panic!("{args:?}"));
    assert!(last_override < subcommand, "{args:?}");
    // Off by default: no driver on an ordinary turn.
    let off = CodexEngine.host_command(&base_req(), "fake-bin").unwrap();
    assert!(overrides(&off.command).get("mcp_servers").is_none());
}

/// Codex 的人工计划审批能力声明:类型化 next_turn,且 plan 重新出现在
/// 支持列表里(resolve_permission 不再静默回退 auto)。
#[test]
fn plan_approval_is_typed_next_turn_and_advertised() {
    assert!(CodexEngine.supported_permissions().contains(&"plan"));
    match CodexEngine.plan_approval() {
        crate::engine::plan_review::PlanApproval::Typed {
            review_kind,
            evidence,
            limitations,
        } => {
            assert_eq!(
                review_kind,
                crate::engine::plan_review::PlanReviewKind::NextTurn
            );
            assert!(evidence.contains("collaborationMode"), "{evidence}");
            assert!(!limitations.is_empty());
        }
        other => panic!("codex must declare typed next_turn plan approval, got {other:?}"),
    }
}

/// exec/WSL fallback 没有 collaborationMode 协议:显式 plan 请求必须
/// fail-closed,不能随 resolve_permission 静默降级为 workspace-write。
#[test]
fn exec_path_refuses_plan_permission() {
    let mut req = base_req();
    req.permission = Some("plan".into());
    let error = match CodexEngine.build_command(&req, "fake-bin") {
        Err(error) => error,
        Ok(_) => panic!("the exec/WSL path must refuse an explicit plan request"),
    };
    assert!(error.contains("app-server"), "{error}");
}

#[test]
fn computer_use_is_refused_on_the_remote_exec_path() {
    // This path only serves a WSL workspace, and the injected driver is
    // the local app's own binary: the distro cannot run it. Refusing up
    // front beats mounting a server that dies on first use.
    let mut req = base_req();
    req.computer_use = Some(true);
    let error = match CodexEngine.build_command(&req, "fake-bin") {
        Err(error) => error,
        Ok(_) => panic!("a remote computer-use launch must be refused"),
    };
    assert!(error.contains("操作电脑"), "{error}");
}

#[test]
fn toml_string_escapes_paths_that_would_read_as_escapes() {
    // codex parses the value as TOML: a bare quoted Windows path would
    // turn \t into a tab and \U into an escape.
    assert_eq!(toml_string(r"C:\tmp\x"), r#""C:\\tmp\\x""#);
    assert_eq!(toml_string("a\"b"), r#""a\"b""#);
}

#[test]
fn channel_toml_is_applied_for_new_and_resumed_sessions_without_auth_in_argv() {
    let provider = serde_json::json!({"settingsConfig": {
        "auth": {"OPENAI_API_KEY":"test-channel-secret"},
        "config": "disable_response_storage = true\nmodel_provider = \"relay\"\nmodel = \"channel-model\"\nmodel_reasoning_effort = \"low\"\n[model_providers.relay]\nname = \"Relay\"\nbase_url = \"https://relay.example/v1\"\nwire_api = \"responses\"\nrequires_openai_auth = true\n[model_providers.relay.http_headers]\nX-Route = \"channel\"\n"
    }});
    for session_id in [None, Some("existing-session".into())] {
        let mut req = base_req();
        req.session_id = session_id;
        req.effort = Some("high".into());
        let command = channel_command(&provider, &req);
        let config = overrides(&command);
        assert_eq!(config["model_provider"].as_str(), Some("relay"));
        assert_eq!(config["model_reasoning_effort"].as_str(), Some("high"));
        assert!(!config.contains_key("model"), "explicit -m wins");
        assert!(!config.contains_key("disable_response_storage"));
        let relay = &config["model_providers"]["relay"];
        assert_eq!(relay["base_url"].as_str(), Some("https://relay.example/v1"));
        assert!(relay.get("http_headers").is_none());
        let header_key = relay["env_http_headers"]["X-Route"].as_str().unwrap();
        assert!(command.as_std().get_envs().any(
            |(key, value)| key == header_key && value == Some(std::ffi::OsStr::new("channel"))
        ));
        assert_eq!(relay["requires_openai_auth"].as_bool(), Some(false));
        assert_eq!(relay["env_key"].as_str(), Some("CCGUI_CODEX_API_KEY"));
        assert!(command
            .as_std()
            .get_envs()
            .any(|(k, v)| k == "CCGUI_CODEX_API_KEY"
                && v == Some(std::ffi::OsStr::new("test-channel-secret"))));
        assert!(!command
            .as_std()
            .get_args()
            .any(|s| s.to_string_lossy().contains("test-channel-secret")));
    }
}

#[test]
fn flat_channels_select_independent_providers_and_models() {
    let mut req = base_req();
    req.model = None;
    let a = channel_command(
        &serde_json::json!({"baseUrl":"https://a.example", "apiKey":"key-a", "model":"model-a"}),
        &req,
    );
    let b = channel_command(
        &serde_json::json!({"baseUrl":"https://b.example", "apiKey":"key-b", "model":"model-b"}),
        &req,
    );
    for (command, base, model) in [
        (&a, "https://a.example", "model-a"),
        (&b, "https://b.example", "model-b"),
    ] {
        let config = overrides(command);
        assert_eq!(config["model_provider"].as_str(), Some("ccgui"));
        assert_eq!(
            config["model_providers"]["ccgui"]["base_url"].as_str(),
            Some(base)
        );
        assert_eq!(config["model"].as_str(), Some(model));
    }
}

const ENDPOINT_A: &str = "http://127.0.0.1:4100/v1";
const ENDPOINT_B: &str = "http://127.0.0.1:4200/v1";

fn imported_channel(text: &str) -> Value {
    crate::cc_switch::convert_provider(
        "codex",
        "test-placeholder",
        &serde_json::json!({"settingsConfig": {
            "config": text,
            "auth": {"OPENAI_API_KEY": "test-placeholder"}
        }}),
    )
}

fn check_destination(text: &str, selected: &str, endpoint: &str) {
    let mut provider = imported_channel(text);
    assert_eq!(provider["settingsConfig"]["config"], text);
    assert_eq!(provider["baseUrl"].as_str(), Some(endpoint));
    // Simulate an older import with stale mirrors, including the raw override.
    provider["baseUrl"] = "http://127.0.0.1:4300/v1".into();
    provider["env"] = serde_json::json!({"OPENAI_BASE_URL": "http://127.0.0.1:4400/v1"});
    let probe = crate::provider_files::safe_provider_probe_config("codex", &provider);
    assert_eq!(probe.base_url.as_deref(), Some(endpoint));
    let env = crate::provider_files::channel_env("codex", &provider).unwrap();
    assert_eq!(
        env.get("OPENAI_BASE_URL").map(String::as_str),
        Some(endpoint)
    );
    let mut command = tokio::process::Command::new("test-placeholder");
    apply_channel(&mut command, &provider, &env, &base_req()).unwrap();
    for config in [
        channel_config(&provider, &env).unwrap(),
        overrides(&command),
    ] {
        assert_eq!(config["model_provider"].as_str(), Some(selected));
        assert_eq!(
            config["model_providers"][selected]["base_url"].as_str(),
            Some(endpoint)
        );
    }
}

fn check_blocked(text: &str, expected: &str) {
    let mut provider = imported_channel(text);
    assert_eq!(provider["settingsConfig"]["config"], text);
    assert!(provider.get("baseUrl").is_none());
    provider["baseUrl"] = ENDPOINT_A.into();
    let probe = crate::provider_files::safe_provider_probe_config("codex", &provider);
    assert!(probe.base_url.is_none());
    assert_eq!(
        crate::provider_files::channel_env("codex", &provider)
            .err()
            .as_deref(),
        Some(expected)
    );
    let env = std::collections::HashMap::from([
        ("OPENAI_BASE_URL".into(), ENDPOINT_A.into()),
        ("OPENAI_API_KEY".into(), "test-placeholder".into()),
    ]);
    assert_eq!(
        channel_config(&provider, &env).err().as_deref(),
        Some(expected)
    );
    let mut command = tokio::process::Command::new("test-placeholder");
    assert_eq!(
        apply_channel(&mut command, &provider, &env, &base_req())
            .err()
            .as_deref(),
        Some(expected)
    );
    assert_eq!(command.as_std().get_args().count(), 0);
}

#[test]
fn imported_channel_uses_only_the_selected_endpoint_in_either_order() {
    let a = format!("endpoint-a = {{ base_url = ' {ENDPOINT_A} ' }}");
    let b = format!("endpoint-b = {{ base_url = '{ENDPOINT_B}' }}");
    for entries in [format!("{a}, {b}"), format!("{b}, {a}")] {
        let tables = format!("model_providers = {{ {entries} }}");
        for (id, url) in [("endpoint-a", ENDPOINT_A), ("endpoint-b", ENDPOINT_B)] {
            check_destination(&format!("model_provider = '{id}'\n{tables}"), id, url);
        }
        check_blocked(&tables, "CCGUI_CODEX_PROVIDER_SELECTION_REQUIRED");
    }
}

#[test]
fn imported_channel_accepts_a_single_table_and_explicit_official() {
    let single = format!("[model_providers.endpoint-a]\nbase_url = '{ENDPOINT_A}'");
    check_destination(&single, "endpoint-a", ENDPOINT_A);
    let flat = imported_channel("");
    let env = crate::provider_files::channel_env("codex", &flat).unwrap();
    let config = channel_config(&flat, &env).unwrap();
    let official = config["model_providers"]["ccgui"]["base_url"]
        .as_str()
        .unwrap();
    check_destination(
        &format!("model_provider = 'openai'\n{single}"),
        "openai",
        official,
    );
    check_destination("model_provider = 'openai'", "openai", official);
}

#[test]
fn imported_channel_rejects_unresolved_selections_and_bad_toml() {
    let single = format!("model_providers.endpoint-a.base_url = '{ENDPOINT_A}'");
    for selection in ["'missing'", "''", "'  '", "42"] {
        check_blocked(
            &format!("model_provider = {selection}\n{single}"),
            "CCGUI_CODEX_PROVIDER_SELECTION_REQUIRED",
        );
    }
    for text in [
        "model_provider = 'missing'",
        "model_providers = []",
        "model_providers.endpoint-a.base_url = 1",
        "model_provider = 'endpoint-a'\nmodel_providers.endpoint-a.name = 'endpoint-a'",
        "model_providers.endpoint-a.base_url = '  '",
    ] {
        check_blocked(text, "CCGUI_CODEX_PROVIDER_SELECTION_REQUIRED");
    }
    check_blocked("[test-placeholder", "Invalid Codex channel config.toml");
}

#[test]
fn native_identity_alone_cannot_launch_or_probe_a_channel() {
    let provider =
        serde_json::json!({"settingsConfig": {"config": "model_provider = 'endpoint-a'"}});
    let env = crate::provider_files::channel_env("codex", &provider).unwrap();
    let config = channel_config(&provider, &env).unwrap();
    assert_eq!(config["model_provider"].as_str(), Some("endpoint-a"));
    assert!(
        crate::provider_files::safe_provider_probe_config("codex", &provider)
            .base_url
            .is_none()
    );
    let mut command = tokio::process::Command::new("test-placeholder");
    assert_eq!(
        apply_channel(&mut command, &provider, &env, &base_req())
            .err()
            .as_deref(),
        Some(SELECTION_REQUIRED)
    );
}

#[test]
fn channel_context_limits_are_process_overrides() {
    let provider = serde_json::json!({"settingsConfig": {"config":
        "model_context_window = 1000000\nmodel_auto_compact_token_limit = 900000"}});
    let command = channel_command(&provider, &base_req());
    let config = overrides(&command);
    assert_eq!(config["model_context_window"].as_integer(), Some(1_000_000));
    assert_eq!(
        config["model_auto_compact_token_limit"].as_integer(),
        Some(900_000)
    );
}

#[test]
fn malformed_channel_toml_fails_without_exposing_source() {
    let mut command = tokio::process::Command::new("codex");
    let provider =
        serde_json::json!({"settingsConfig":{"config":"key = super-secret-invalid-toml"}});
    let error =
        apply_channel(&mut command, &provider, &Default::default(), &base_req()).unwrap_err();
    assert_eq!(error, "Invalid Codex channel config.toml");
}

#[test]
fn effort_and_fast_tier_pass_through() {
    let mut req = base_req();
    req.effort = Some("ultra".into());
    req.service_tier = Some("priority".into());
    let args = argv(&req);
    assert!(args.iter().any(|a| a == "model_reasoning_effort=\"ultra\""));
    assert!(args.iter().any(|a| a == "service_tier=\"priority\""));
}

#[test]
fn app_server_resumes_never_set_a_process_tier_before_validation() {
    for tier in ["priority", "default", "invalid"] {
        let req = SendRequest {
            session_id: Some("thread".into()),
            service_tier: Some(tier.into()),
            ..base_req()
        };
        let built = CodexEngine.host_command(&req, "fake-bin");
        if tier == "invalid" {
            assert!(built.is_err());
        } else {
            assert!(!overrides(&built.unwrap().command).contains_key("service_tier"));
        }
    }
}

#[test]
fn wsl_uses_app_server_only_to_enable_fast_on_resume() {
    for (session, tier, server, disabled) in [
        (Some("thread"), Some("default"), false, true),
        (Some("thread"), Some("priority"), true, false),
        (Some("thread"), None, false, false),
        (None, Some("default"), false, false),
        (None, Some("priority"), false, false),
        (None, None, false, false),
    ] {
        let req = SendRequest {
            wsl: true,
            session_id: session.map(str::to_owned),
            service_tier: tier.map(str::to_owned),
            ..base_req()
        };
        let built = CodexEngine.build_command(&req, "fake-bin").unwrap();
        let args: Vec<_> = built.command.as_std().get_args().collect();
        assert_eq!(args.iter().any(|a| *a == "app-server"), server);
        assert_eq!(args.iter().any(|a| *a == "exec"), !server);
        assert_eq!(built.keep_stdin_open, server);
        assert_eq!(built.stdin_payload.is_none(), server);
        if server {
            assert!(args
                .iter()
                .any(|a| *a == "features.skill_mcp_dependency_install=false"));
            assert!(args
                .windows(2)
                .any(|a| a[0] == "--disable" && a[1] == "default_mode_request_user_input"));
        }
        let config = overrides(&built.command);
        assert_eq!(
            config.get("service_tier").and_then(toml::Value::as_str),
            if server { None } else { tier }
        );
        assert_eq!(
            config
                .get("features")
                .and_then(|f| f.get("fast_mode"))
                .and_then(toml::Value::as_bool),
            disabled.then_some(false),
            "{session:?} {tier:?}"
        );
    }
}

#[test]
fn wsl_priority_resumes_still_reject_host_only_capabilities() {
    let req = SendRequest {
        wsl: true,
        session_id: Some("thread".into()),
        service_tier: Some("priority".into()),
        ..base_req()
    };
    for invalid in [
        SendRequest {
            permission: Some("plan".into()),
            ..req.clone()
        },
        SendRequest {
            permission: Some(super::super::codex_read_only::PERMISSION.into()),
            ..req.clone()
        },
        SendRequest {
            computer_use: Some(true),
            ..req.clone()
        },
        SendRequest {
            memory_bot: Some("bot".into()),
            ..req
        },
    ] {
        assert!(CodexEngine.build_command(&invalid, "fake-bin").is_err());
    }
}

#[test]
fn max_effort_is_not_clamped_to_xhigh() {
    let mut req = base_req();
    req.effort = Some("max".into());
    let args = argv(&req);
    assert!(args.iter().any(|a| a == "model_reasoning_effort=\"max\""));
    assert!(!args.iter().any(|a| a.contains("xhigh")));
}

#[test]
fn host_command_carries_effort_override() {
    let mut req = base_req();
    req.effort = Some("high".into());
    let built = CodexEngine.host_command(&req, "fake-bin").unwrap();
    let args: Vec<String> = built
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert!(args.iter().any(|a| a == "model_reasoning_effort=\"high\""));
}

/// Native identity makes Codex treat the app-server client as first-party,
/// which unlocks skill MCP-dependency auto-install. Under approval "never"
/// plus full access it writes the skill's MCP servers into the global
/// config.toml without asking (verified on codex 0.167, repo-provided
/// skills included), so every app-server launch must keep it off.
#[test]
fn host_command_disables_skill_mcp_dependency_install() {
    for permission in [Some("bypass"), Some("auto"), Some("plan"), None] {
        let mut req = base_req();
        req.permission = permission.map(str::to_string);
        let built = CodexEngine.host_command(&req, "fake-bin").unwrap();
        assert_eq!(
            overrides(&built.command)
                .get("features")
                .and_then(|features| features.get("skill_mcp_dependency_install")),
            Some(&toml::Value::Boolean(false)),
            "{permission:?}"
        );
        let args: Vec<String> = built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        let flag = args
            .iter()
            .position(|a| a == "features.skill_mcp_dependency_install=false")
            .unwrap_or_else(|| panic!("{args:?}"));
        let subcommand = args
            .iter()
            .position(|a| a == "app-server")
            .unwrap_or_else(|| panic!("{args:?}"));
        assert!(flag < subcommand, "{args:?}");
    }
}

fn parse(line: &str) -> Vec<EngineEvent> {
    let mut out = Vec::new();
    CodexEngine.parse_line(line, &mut out);
    out
}

/// Captured live from `codex exec --json` against a mock endpoint that
/// drops the SSE stream: codex announces every retry as an `error` event
/// and only `turn.failed` ends the turn. Handling these as terminal
/// settled the UI — and killed the CLI — on the first reconnect, so the
/// turn died at 1/5 instead of continuing to completion.
#[test]
fn reconnect_notice_is_live_retry_progress() {
    let line = r#"{"type":"error","message":"Reconnecting... 1/5 (stream disconnected before completion: stream closed before response.completed)"}"#;
    match &parse(line)[..] {
        [EngineEvent::Retry {
            attempt,
            max,
            message,
        }] => {
            assert_eq!((*attempt, *max), (1, 5));
            assert!(message.contains("stream disconnected"));
        }
        other => panic!("expected live retry progress, got {other:?}"),
    }
}

/// The bare error line codex emits right before `turn.failed` repeats the
/// final message; the terminal signal is the `turn.failed` event itself.
#[test]
fn turn_failed_is_the_terminal_error() {
    // A non-reconnect error line is a notice, not retry progress.
    match &parse(
        r#"{"type":"error","message":"unexpected status 401 Unauthorized: Incorrect API key provided: x."}"#,
    )[..]
    {
        [EngineEvent::Warn(_)] => {}
        other => panic!("expected warn for the retry notice, got {other:?}"),
    }
    // turn.failed carries the terminal error text to the banner.
    match &parse(
        r#"{"type":"turn.failed","error":{"message":"unexpected status 401 Unauthorized: Incorrect API key provided: x."}}"#,
    )[..]
    {
        [EngineEvent::Error(message)] => assert!(message.contains("401 Unauthorized")),
        other => panic!("expected terminal error, got {other:?}"),
    }
}

/// A successful turn after retries must still complete normally.
#[test]
fn turn_completed_after_retries_still_dones() {
    let mut out = Vec::new();
    CodexEngine.parse_line(
        r#"{"type":"error","message":"Reconnecting... 2/5 (stream disconnected before completion: x)"}"#,
        &mut out,
    );
    CodexEngine.parse_line(r#"{"type":"turn.completed","usage":null}"#, &mut out);
    assert!(matches!(out[0], EngineEvent::Retry { .. }));
    assert!(matches!(out[1], EngineEvent::Done { .. }));
}

/// Help shape verified live against codex-cli 0.153.0: `--json` under
/// Options, `resume` under Commands.
#[test]
fn exec_help_gate_requires_json_flag_and_resume() {
    let current =
        "Usage: codex exec [OPTIONS] [PROMPT]\n\nCommands:\n  resume  Resume a previous session\n\nOptions:\n      --json";
    assert!(exec_help_supported(current, false));
    assert!(exec_help_supported(current, true));

    // Pre-exec-transport CLIs render no --json flag on exec.
    let legacy = "Usage: codex exec [OPTIONS] [PROMPT]\n\nOptions:\n  --full-auto";
    assert!(!exec_help_supported(legacy, false));

    // --json without the resume subcommand: new sessions fine,
    // continuing one must be refused with the upgrade message.
    let no_resume = "Usage: codex exec [OPTIONS] [PROMPT]\n\nOptions:\n      --json";
    assert!(exec_help_supported(no_resume, false));
    assert!(!exec_help_supported(no_resume, true));
}

/// A binary that cannot even be spawned must not be blocked by the
/// preflight: the real spawn's own error is clearer than a probe flake.
#[tokio::test]
async fn preflight_never_blocks_on_probe_flake() {
    assert!(check_exec_support("/nonexistent/codex-bin-xyz", true)
        .await
        .is_ok());
}
