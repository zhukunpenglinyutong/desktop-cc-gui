use super::*;

#[test]
fn list_engines_ipc_runs_off_handler_thread() {
    let app = tauri::test::mock_builder()
        .invoke_handler(tauri::generate_handler![list_engines])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let window = tauri::WebviewWindowBuilder::new(&app, "engine-test", Default::default())
        .build()
        .unwrap();
    let handler_thread = std::thread::current().id();
    let (sender, receiver) = std::sync::mpsc::channel();
    let webview: &tauri::Webview<tauri::test::MockRuntime> = window.as_ref();
    webview.clone().on_message(
        tauri::webview::InvokeRequest {
            cmd: "list_engines".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: if cfg!(windows) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .unwrap(),
            body: tauri::ipc::InvokeBody::default(),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.to_string(),
        },
        Box::new(move |_, _, response, _, _| {
            sender
                .send((std::thread::current().id(), response))
                .unwrap();
        }),
    );
    let (response_thread, response) = receiver
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    assert!(matches!(response, tauri::ipc::InvokeResponse::Ok(_)));
    assert_ne!(
        handler_thread, response_thread,
        "engine detection ran inline on the IPC handler"
    );
}

#[test]
fn every_registered_engine_has_an_adapter() {
    for id in crate::config::ENGINES {
        assert!(engine_by_id(id).is_some(), "{id}");
    }
}

/// 工具白名单是显式能力：只有实现了约束的引擎才允许被任务工作台
/// 用于只读节点，其余引擎必须在启动时被拒绝。
#[test]
fn tool_constraint_support_is_explicit() {
    assert!(engine_by_id("claude").unwrap().supports_tool_constraints());
    assert!(engine_by_id("pi").unwrap().supports_tool_constraints());
    for id in ["codex", "omp", "grok", "kimi"] {
        assert!(
            !engine_by_id(id).unwrap().supports_tool_constraints(),
            "{id}"
        );
    }
}

fn req(permission: Option<&str>) -> SendRequest {
    SendRequest {
        session_id: None,
        workspace: PathBuf::from("/tmp"),
        prompt: "hi".to_string(),
        prompt_contributions: Vec::new(),
        native_compact: false,
        images: Vec::new(),
        model: None,
        effort: None,
        service_tier: None,
        permission: permission.map(str::to_string),
        additional_dirs: Vec::new(),
        provider_id: None,
        computer_use: None,
        memory_bot: None,
        allowed_tools: None,
        no_tools: false,
        workspace_extensions: false,
    }
}

#[test]
fn workspace_extensions_require_local_unrestricted_launch_and_a_real_mount() {
    use crate::workspace_extensions::{save_omp, save_pi};
    let scratch = crate::plugins::test_support::Scratch::new();
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    let workspace = scratch.path("project");
    std::fs::create_dir(&workspace).unwrap();
    let path = workspace.to_str().unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id, path, name) VALUES ('w', ?1, 'local')",
            [path],
        )
        .unwrap();
    let enabled = |engine: &str, remote, limited, no_tools| {
        let mut request = req(None);
        request.workspace = workspace.clone();
        if limited {
            request.allowed_tools = Some(vec!["read".into()]);
        }
        request.no_tools = no_tools;
        workspace_extensions_for_launch(&db, engine, &mut request, remote)
    };
    assert_eq!(enabled("pi", false, false, false), Ok(false));
    save_pi(&db, "w", path, true).unwrap();
    save_omp(&db, true).unwrap();
    let dir = pi_family::omp_workspace_extension_dir(&workspace);
    assert_eq!(enabled("omp", false, false, false), Ok(false));
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    std::fs::write(&dir, b"not a directory").unwrap();
    assert_eq!(enabled("omp", false, false, false), Ok(false));
    std::fs::remove_file(&dir).unwrap();
    std::fs::create_dir(&dir).unwrap();
    for engine in ["pi", "omp", "codex"] {
        assert_eq!(enabled(engine, false, false, false), Ok(engine != "codex"));
        for remote in [true, false] {
            for (limited, no_tools) in [(true, false), (false, true), (true, true)] {
                assert_eq!(enabled(engine, remote, limited, no_tools), Ok(false));
            }
        }
    }
    assert_eq!(enabled("pi", true, false, false), Ok(false));
    assert!(enabled("omp", true, false, false)
        .unwrap_err()
        .contains("WSL"));
    save_omp(&db, false).unwrap();
    assert_eq!(enabled("omp", true, false, false), Ok(false));
    assert_eq!(enabled("omp", false, false, false), Ok(false));
    assert_eq!(enabled("pi", false, false, false), Ok(true));
}

#[test]
fn workspace_extensions_reject_partial_wsl_registrations_before_local_mount() {
    let scratch = crate::plugins::test_support::Scratch::new();
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    let workspace = scratch.path("project");
    let path = workspace.to_str().unwrap();
    std::fs::create_dir_all(pi_family::omp_workspace_extension_dir(&workspace)).unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id, path, name, meta) VALUES ('w', ?1, 'remote', ?2)",
            [path, r#"{"wsl":{"distro":"Ubuntu"}}"#],
        )
        .unwrap();
    assert!(wsl_transport::transport_for_workspace(&db, path).is_none());
    let mut request = req(None);
    request.workspace = workspace;
    for enabled in [true, false] {
        crate::workspace_extensions::save_omp(&db, enabled).unwrap();
        let err = workspace_extensions_for_launch(&db, "omp", &mut request, false).unwrap_err();
        assert!(err.contains("WSL"));
    }
}

#[test]
fn workspace_extensions_pin_the_verified_pi_transcript_and_recheck_its_cwd() {
    let _home = super::launch_tests::ScratchHome::new();
    let scratch = crate::plugins::test_support::Scratch::new();
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    let workspace = scratch.path("A");
    let other = scratch.path("B");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&other).unwrap();
    let path = workspace.to_str().unwrap();
    let file = scratch.path("session.jsonl");
    let filename = file.to_str().unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id, path, name) VALUES ('a', ?1, 'A')",
            [path],
        )
        .unwrap();
    db.0.lock().execute(
        "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms)
         VALUES ('pi', 'sid', ?1, ?2, 0, 0)", [path, filename],
    ).unwrap();
    crate::workspace_extensions::save_pi(&db, "a", path, true).unwrap();
    let launch = |session: Option<&str>| {
        let mut request = req(None);
        request.workspace = workspace.clone();
        request.session_id = session.map(str::to_owned);
        request.workspace_extensions =
            workspace_extensions_for_launch(&db, "pi", &mut request, false).unwrap();
        argv(&pi_family::pi(), &request)
    };
    let approved = |session: Option<&str>| launch(session).iter().any(|arg| arg == "--approve");
    let header = |id: &str, cwd: &Path| {
        let line = serde_json::json!({"type":"session", "id":id, "cwd":cwd});
        std::fs::write(&file, format!("{line}\n")).unwrap();
    };
    assert!(approved(None));
    assert!(!approved(Some("sid")));
    assert!(!approved(Some("unknown")));
    header("sid", &workspace);
    db.0.lock()
        .execute("UPDATE sessions SET workspace_path='unrelated'", [])
        .unwrap();
    assert!(!approved(Some("sid")));
    assert!(!approved(Some(filename)));
    db.0.lock()
        .execute("UPDATE sessions SET workspace_path=?1", [path])
        .unwrap();
    for selector in ["sid", filename] {
        header("sid", &workspace);
        let args = launch(Some(selector));
        assert!(args.iter().any(|arg| arg == "--approve"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "--session" && pair[1] == filename));
        header("sid", &other);
        assert!(!approved(Some(selector)));
        header("other-id", &workspace);
        assert!(!approved(Some(selector)));
        std::fs::write(&file, "{}\n").unwrap();
        assert!(!approved(Some(selector)));
    }
}

#[test]
fn pi_read_only_launch_disables_all_extensions_on_start_and_resume() {
    for session_id in [None, Some("existing-session".to_string())] {
        let mut request = req(None);
        request.session_id = session_id;
        request.workspace_extensions = true;
        request.allowed_tools = Some(vec![
            "read".into(),
            "grep".into(),
            "find".into(),
            "ls".into(),
        ]);
        let args = argv(&pi_family::pi(), &request);
        assert!(args
            .windows(2)
            .any(|args| args == ["--tools", "read,grep,find,ls"]));
        assert!(args.contains(&"--no-extensions".to_string()));
        assert!(!args.contains(&"--extension".to_string()));
        assert!(!args.contains(&"--approve".to_string()));
        assert!(!args.contains(&"--auto-approve".to_string()));
    }
}

#[test]
fn pi_read_only_rejects_empty_writable_and_custom_tools() {
    for tools in [
        vec![],
        vec![""],
        vec!["read", "bash"],
        vec!["write"],
        vec!["edit"],
        vec!["custom"],
        vec!["read,bash"],
    ] {
        let mut request = req(None);
        request.allowed_tools = Some(tools.into_iter().map(str::to_string).collect());
        assert!(pi_family::pi().build_command(&request, "pi").is_err());
    }
}

#[test]
fn pi_read_only_rejects_computer_use_and_omp_constraints() {
    let mut request = req(None);
    request.allowed_tools = Some(vec!["read".into()]);
    assert!(pi_family::omp().build_command(&request, "omp").is_err());
    request.computer_use = Some(true);
    assert!(pi_family::pi().build_command(&request, "pi").is_err());
}

/// 纯文本轮次（插件介绍翻译）：claude 必须卸掉全部内置工具、不连 MCP、
/// 不预批任何工具、不落盘会话。
#[test]
fn claude_no_tools_launch_strips_tools_and_mcp() {
    let mut request = req(Some("bypass"));
    request.no_tools = true;
    let args = argv(&claude::ClaudeEngine::new(), &request);
    assert!(args.windows(2).any(|w| w == ["--tools", ""]));
    assert!(args.contains(&"--strict-mcp-config".to_string()));
    assert!(args.contains(&"--no-session-persistence".to_string()));
    assert!(args
        .windows(2)
        .any(|w| w == ["--permission-mode", "default"]));
    for forbidden in [
        "--allowedTools",
        "--mcp-config",
        "--dangerously-skip-permissions",
        "--add-dir",
    ] {
        assert!(
            !args.contains(&forbidden.to_string()),
            "{forbidden} in {args:?}"
        );
    }
}

#[test]
fn pi_no_tools_launch_disables_tools_mcp_and_extensions() {
    let mut request = req(None);
    request.no_tools = true;
    request.workspace_extensions = true;
    let args = argv(&pi_family::pi(), &request);
    for flag in ["--no-tools", "--no-mcp", "--no-extensions", "--no-session"] {
        assert!(
            args.contains(&flag.to_string()),
            "{flag} missing from {args:?}"
        );
    }
    assert!(!args.contains(&"--extension".to_string()));
    assert!(!args.contains(&"--approve".to_string()));
    assert!(!args.contains(&"--tools".to_string()));
    assert!(!pi_family::loads_served_model_bridge("pi", &request));
}

#[test]
fn no_tools_is_refused_where_it_cannot_be_honored() {
    let mut request = req(None);
    request.no_tools = true;
    assert!(pi_family::omp().build_command(&request, "omp").is_err());
    request.allowed_tools = Some(vec!["read".into()]);
    assert!(pi_family::pi().build_command(&request, "pi").is_err());
    for engine in [
        "codex",
        "grok",
        "kimi",
        "opencode",
        "codebuddy",
        "omp",
        "agy",
    ] {
        let engine_impl = engine_by_id(engine).unwrap();
        assert!(
            !engine_impl.supports_no_tools(),
            "{engine} claims tool-less support"
        );
    }
    assert!(engine_by_id("claude").unwrap().supports_no_tools());
    assert!(engine_by_id("pi").unwrap().supports_no_tools());
}

#[test]
fn pi_read_only_rejects_session_file_destinations() {
    for session in ["/tmp/plan.jsonl", "relative.jsonl", "../plan", "C:\\plan"] {
        let mut request = req(None);
        request.allowed_tools = Some(vec!["read".into()]);
        request.session_id = Some(session.into());
        assert!(
            pi_family::pi().build_command(&request, "pi").is_err(),
            "{session}"
        );
    }
}

#[test]
fn pi_unrestricted_launch_keeps_the_ask_extension() {
    let args = argv(&pi_family::pi(), &req(None));
    assert!(args.contains(&"--extension".to_string()));
    assert!(!args.contains(&"--no-extensions".to_string()));
    assert!(!args.contains(&"--tools".to_string()));
}

#[test]
fn plugin_read_only_is_opt_in_and_fails_closed() {
    for engine in crate::config::ENGINES {
        assert_eq!(plugin_agent_tools(engine, None).unwrap(), None);
        assert_eq!(plugin_agent_tools(engine, Some(false)).unwrap(), None);
        if !matches!(engine, "pi" | "codex") {
            assert!(plugin_agent_tools(engine, Some(true)).is_err(), "{engine}");
        }
    }
    assert_eq!(
        plugin_agent_tools("pi", Some(true)).unwrap(),
        Some(vec![
            "read".into(),
            "grep".into(),
            "find".into(),
            "ls".into()
        ])
    );
    assert!(plugin_agent_tools("unknown", Some(true)).is_err());
    assert_eq!(plugin_agent_tools("codex", Some(true)).unwrap(), None);
}

fn argv(engine: &dyn Engine, req: &SendRequest) -> Vec<String> {
    let built = engine.build_command(req, "fake-bin").unwrap();
    built
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect()
}

mod inputs;
mod modes;
mod mounts;
