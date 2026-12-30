use super::*;

#[test]
fn claude_computer_use_mounts_driver_mcp_and_preapproves_it() {
    let mut request = req(None);
    request.computer_use = Some(true);
    let args = argv(&claude::ClaudeEngine::new(), &request);
    let at = args
        .iter()
        .position(|a| a == "--mcp-config")
        .unwrap_or_else(|| panic!("{args:?}"));
    let config: Value =
        serde_json::from_str(&args[at + 1]).expect("mcp config must be inline JSON");
    let server = &config["mcpServers"]["ccgui-computer"];
    assert_eq!(server["args"], serde_json::json!([]));
    // The driver is the separate helper binary, never this executable.
    assert_eq!(
        std::path::Path::new(server["command"].as_str().unwrap_or_default())
            .file_stem()
            .and_then(|s| s.to_str()),
        Some(crate::computer_use::HELPER_BIN)
    );
    // Pre-approved: a click-per-approval loop would be unusable.
    let tools_at = args
        .iter()
        .position(|a| a == "--allowedTools")
        .unwrap_or_else(|| panic!("{args:?}"));
    assert!(
        args[tools_at + 1..].contains(&"mcp__ccgui-computer".to_string()),
        "{args:?}"
    );
    // Off by default: no driver, no pre-approval.
    let off = argv(&claude::ClaudeEngine::new(), &req(None));
    assert!(!off.contains(&"--mcp-config".to_string()));
    assert!(!off.contains(&"mcp__ccgui-computer".to_string()));
}

#[test]
fn claude_memory_mounts_tool_mcp_and_preapproves_it() {
    let mut request = req(None);
    request.memory_bot = Some("bot-1".into());
    let args = argv(&claude::ClaudeEngine::new(), &request);
    let at = args
        .iter()
        .position(|a| a == "--mcp-config")
        .unwrap_or_else(|| panic!("{args:?}"));
    let config: Value =
        serde_json::from_str(&args[at + 1]).expect("mcp config must be inline JSON");
    let server = &config["mcpServers"]["ccgui-memory"];
    assert_eq!(
        server["args"],
        serde_json::json!(["--memory-mcp", "--bot-id", "bot-1"])
    );
    // 单条 --allowedTools 前缀覆盖该服务器的全部工具。
    let tools_at = args
        .iter()
        .position(|a| a == "--allowedTools")
        .unwrap_or_else(|| panic!("{args:?}"));
    assert!(
        args[tools_at + 1..].contains(&"mcp__ccgui-memory".to_string()),
        "{args:?}"
    );
    // 两个工具同时开启时合并进同一个 --mcp-config。
    let mut both = request.clone();
    both.computer_use = Some(true);
    let args = argv(&claude::ClaudeEngine::new(), &both);
    assert_eq!(
        args.iter().filter(|a| *a == "--mcp-config").count(),
        1,
        "{args:?}"
    );
    let at = args.iter().position(|a| a == "--mcp-config").unwrap();
    let config: Value = serde_json::from_str(&args[at + 1]).unwrap();
    assert!(config["mcpServers"]["ccgui-memory"].is_object());
    assert!(config["mcpServers"]["ccgui-computer"].is_object());
    // 默认不挂：也没有任何 mcp__ 前缀被预批准。
    let off = argv(&claude::ClaudeEngine::new(), &req(None));
    assert!(!off.contains(&"--mcp-config".to_string()));
    assert!(!off.iter().any(|a| a.starts_with("mcp__")));
}

#[test]
fn codex_memory_mounts_tool_mcp_through_process_overrides() {
    let mut request = req(None);
    request.memory_bot = Some("bot-1".into());
    let built = codex::CodexEngine
        .host_command(&request, "fake-bin")
        .unwrap();
    let args: Vec<String> = built
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert!(
        args.iter()
            .any(|a| a.starts_with("mcp_servers.ccgui-memory.command=")),
        "{args:?}"
    );
    let args_value = args
        .iter()
        .find(|a| a.starts_with("mcp_servers.ccgui-memory.args="))
        .unwrap_or_else(|| panic!("{args:?}"));
    assert!(args_value.contains("--memory-mcp"), "{args_value}");
    assert!(args_value.contains("\"bot-1\""), "{args_value}");
    // 默认不挂。
    let off = codex::CodexEngine
        .host_command(&req(None), "fake-bin")
        .unwrap();
    assert!(!off
        .command
        .as_std()
        .get_args()
        .any(|a| a.to_string_lossy().contains("ccgui-memory")));
}

#[test]
fn engine_info_exposes_computer_use_support_under_its_camel_case_key() {
    // The composer's /ccgui-cua gate reads `supportsComputerUse` off
    // list_engines; a rename (or a lost rename_all) would make the field
    // read undefined and refuse every engine. Pin the wire name.
    let info = EngineInfo {
        id: "claude".into(),
        available: true,
        detection: resolve::CliDetection::Searching,
        enabled: true,
        plan: PlanApproval::Legacy,
        supports_images: true,
        supports_computer_use: true,
        supports_memory: true,
        supports_effort: true,
        supports_tool_constraints: false,
        permissions: vec!["auto".into()],
    };
    let json = serde_json::to_value(&info).expect("EngineInfo serializes");
    assert_eq!(json["supportsComputerUse"], serde_json::json!(true));
    assert_eq!(json["supportsMemory"], serde_json::json!(true));
    assert_eq!(json["detection"], serde_json::json!("searching"));
    assert!(json.get("supports_computer_use").is_none());
}
