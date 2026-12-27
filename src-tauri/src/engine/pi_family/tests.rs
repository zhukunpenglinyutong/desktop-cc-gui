use super::*;

use super::stream::parse_pi_family_line;
#[path = "tests/models.rs"]
mod models;
#[path = "tests/stream.rs"]
mod stream_tests;
#[path = "tests/terminal.rs"]
mod terminal;
#[path = "tests/tools.rs"]
mod tools;
fn plan_req(permission: Option<&str>) -> SendRequest {
    SendRequest {
        session_id: None,
        workspace: std::path::PathBuf::from("/tmp/ccgui-pi-family-test"),
        prompt: "规划一下".to_string(),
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

fn argv_of(built: &BuiltCommand) -> Vec<String> {
    built
        .command
        .as_std()
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect()
}

struct ScratchHome {
    dir: std::path::PathBuf,
    previous_home: Option<std::ffi::OsString>,
    previous_profile: Option<std::ffi::OsString>,
    _lock: parking_lot::MutexGuard<'static, ()>,
}

impl ScratchHome {
    fn new() -> Self {
        let lock = crate::paths::HOME_ENV_LOCK.lock();
        let dir = std::env::temp_dir().join(format!(
            "ccgui-workspace-extensions-{}",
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
fn workspace_extensions_pi_approves_only_when_enabled_and_keeps_ask_bridge() {
    let home = ScratchHome::new();
    let mut req = plan_req(None);
    req.workspace = home.dir.join("中文 workspace");
    std::fs::create_dir_all(&req.workspace).unwrap();
    // Trust belongs to the CLI; neither switch position writes it.
    let agent = home.dir.join(".pi").join("agent");
    std::fs::create_dir_all(&agent).unwrap();
    let trust = agent.join("trust.json");
    std::fs::write(&trust, "native trust sentinel").unwrap();
    for enabled in [false, true, false] {
        req.workspace_extensions = enabled;
        let built = pi().build_command(&req, "fake-pi").unwrap();
        let args = argv_of(&built);
        assert_eq!(
            args.iter().filter(|arg| *arg == "--approve").count(),
            usize::from(enabled)
        );
        assert!(!args.iter().any(|arg| matches!(
            arg.as_str(),
            "--no-approve" | "--auto-approve" | "--no-extensions"
        )));
        assert!(args.windows(2).any(|pair| pair == ["--mode", "rpc"]));
        assert_eq!(args.iter().filter(|arg| *arg == "--extension").count(), 1);
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "--extension" && pair[1].ends_with("ccgui-ask-bridge.ts")));
        assert!(built.keep_stdin_open);
        assert_eq!(
            std::fs::read_to_string(&trust).unwrap(),
            "native trust sentinel"
        );
        assert!(!req.workspace.join(".pi").exists());
    }
}

#[test]
fn workspace_extensions_omp_route_and_command_follow_each_launch() {
    use crate::engine::omp_daemon::should_use_daemon;

    let home = ScratchHome::new();
    let a = home.dir.join("中文 workspace A");
    let b = home.dir.join("workspace B");
    for workspace in [&a, &b] {
        std::fs::create_dir_all(workspace.join(".pi").join("extensions")).unwrap();
    }
    // The launch gate snapshots existence and authorization before building
    // the command. An ordinary send must run that very command when mounted.
    for permission in [None, Some("auto"), Some("bypass"), Some("plan")] {
        let plan = permission == Some("plan");
        for (workspace, mounted, session) in [
            (&a, false, None),
            (&a, true, None),
            (&b, true, None),
            (&a, true, Some("session-a")),
            (&a, false, Some("session-a")),
        ] {
            let mut req = plan_req(permission);
            req.workspace = workspace.clone();
            req.workspace_extensions = mounted;
            req.session_id = session.map(str::to_string);
            assert_eq!(should_use_daemon("omp", &req, false), !plan && !mounted);
            let built = omp().build_command(&req, "fake-omp");
            if plan && session.is_some() {
                assert!(built.is_err());
                continue;
            }
            let built = built.unwrap();
            let args = argv_of(&built);
            let mounts: Vec<_> = args
                .windows(2)
                .filter(|pair| pair[0] == "--extension")
                .map(|pair| std::path::Path::new(&pair[1]))
                .collect();
            assert_eq!(mounts.len(), usize::from(!plan) + usize::from(mounted));
            assert_eq!(
                mounts.iter().any(|p| p.ends_with("ccgui-ask-bridge.ts")),
                !plan
            );
            let dir = workspace.join(".pi").join("extensions");
            assert_eq!(mounts.contains(&dir.as_path()), mounted);
            assert!(args
                .windows(2)
                .any(|p| p == ["--mode", if plan { "acp" } else { "rpc-ui" }]));
            assert_eq!(
                args.windows(2)
                    .find(|p| p[0] == "--resume")
                    .map(|p| p[1].as_str()),
                session
            );
            assert_eq!(
                args.iter().any(|arg| arg == "--auto-approve"),
                permission == Some("bypass")
            );
            assert_eq!(built.keep_stdin_open, !plan);
            assert_eq!(built.stdin_payload.is_some(), !plan);
            for forbidden in [
                "--approve",
                "--no-approve",
                "--plan-yolo",
                "--plan-yolo-into",
                "--no-extensions",
            ] {
                assert!(!args.iter().any(|arg| arg == forbidden), "{args:?}");
            }
            assert!(
                !workspace.join(".omp").exists(),
                "native .omp discovery is untouched"
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires a local OMP executable (CCGUI_SMOKE_OMP_BIN or omp on PATH)"]
#[allow(clippy::await_holding_lock)]
async fn workspace_extensions_native_omp_runs_only_its_own_marker() {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    let home = ScratchHome::new();
    assert!(crate::paths::app_home().starts_with(&home.dir));
    let bin = std::env::var("CCGUI_SMOKE_OMP_BIN").unwrap_or_else(|_| "omp".into());
    let agent = home.dir.join("agent");
    std::fs::create_dir_all(&agent).unwrap();
    // Even get_state needs a selected model in a clean OMP installation.
    // No prompt is sent. The loopback-only provider has no live backend.
    let models = serde_json::json!({"providers": {"ccgui-probe": {
        "baseUrl":"http://127.0.0.1:1/v1", "api":"openai-completions", "apiKey":"offline-probe-only",
        "models":[{"id":"probe", "name":"Probe", "reasoning":false, "input":["text"],
            "contextWindow":4096, "maxTokens":64,
            "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0}}]
    }}});
    std::fs::write(agent.join("models.yml"), models.to_string()).unwrap();
    let db = crate::db::Db::open_at(&home.dir.join("app.db")).unwrap();
    crate::workspace_extensions::save_omp(&db, true).unwrap();
    let run = |name: &'static str, permission: &'static str| {
        let marker = home.dir.join(format!("loaded-{name}.txt"));
        let mut req = plan_req(Some(permission));
        req.model = Some("ccgui-probe/probe".into());
        req.workspace = home.dir.join(format!("workspace {name}"));
        let dir = req.workspace.join(".pi").join("extensions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("marker.ts"),
            format!(
                r#"import {{ appendFileSync }} from "node:fs";
export default function () {{ appendFileSync(process.env.CCGUI_MARKER, "{name}"); }}"#
            ),
        )
        .unwrap();
        req.workspace_extensions =
            super::super::workspace_extensions_for_launch(&db, "omp", &mut req, false).unwrap();
        assert!(!crate::engine::omp_daemon::should_use_daemon(
            "omp", &req, false
        ));
        let mut cmd = omp().build_command(&req, &bin).unwrap().command;
        cmd.env_clear()
            .env("HOME", &home.dir)
            .env("USERPROFILE", &home.dir)
            .env("APPDATA", &home.dir)
            .env("LOCALAPPDATA", &home.dir)
            .env("TEMP", &home.dir)
            .env("TMP", &home.dir)
            .env("TMPDIR", &home.dir)
            .env("PI_CODING_AGENT_DIR", &agent)
            .env("OMP_CODING_AGENT_DIR", &agent)
            .env("PI_OFFLINE", "1")
            .env("OMP_OFFLINE", "1")
            .env("CCGUI_MARKER", &marker)
            .current_dir(&req.workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for key in ["PATH", "SystemRoot", "PATHEXT"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        #[cfg(windows)]
        crate::engine::hide_console(&mut cmd);
        // Only query local state. Never send the queued prompt to a model.
        let mut child = cmd.spawn().unwrap();
        async move {
            let output = tokio::time::timeout(std::time::Duration::from_secs(30), async {
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(b"{\"id\":\"probe\",\"type\":\"get_state\"}\n")
                    .await
                    .unwrap();
                child.wait_with_output().await.unwrap()
            })
            .await
            .expect("OMP rpc-ui did not exit on EOF");
            assert!(output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).lines().any(|line| {
                    serde_json::from_str::<Value>(line).is_ok_and(|frame| {
                        frame["id"] == "probe"
                            && frame["success"] == true
                            && frame["data"]["sessionId"].is_string()
                    })
                }),
                "no successful get_state response: {output:?}"
            );
            assert_eq!(std::fs::read_to_string(&marker).unwrap(), name);
        }
    };
    tokio::join!(run("A", "auto"), run("B", "bypass"));
}

#[test]
fn workspace_extensions_cannot_bypass_tool_restrictions() {
    let home = ScratchHome::new();
    let mut req = plan_req(None);
    req.workspace = home.dir.join("restricted workspace");
    std::fs::create_dir_all(req.workspace.join(".pi").join("extensions")).unwrap();
    for no_tools in [false, true] {
        req.no_tools = no_tools;
        req.allowed_tools = (!no_tools).then(|| vec!["read".into()]);
        req.workspace_extensions = true;
        let args = argv_of(&pi().build_command(&req, "fake-pi").unwrap());
        assert!(args.iter().any(|arg| arg == "--no-extensions"));
        for forbidden in ["--extension", "--approve", "--auto-approve"] {
            assert!(!args.iter().any(|arg| arg == forbidden), "{args:?}");
        }
        for permission in [None, Some("plan".to_string())] {
            req.permission = permission;
            assert!(omp().build_command(&req, "fake-omp").is_err());
        }
    }
}

#[test]
fn omp_native_compact_uses_the_rpc_command_and_nothing_else_does() {
    // ccgui 的内置 /compact：OMP 改走原生 compact 命令。
    let mut req = plan_req(None);
    req.prompt = "/compact".to_string();
    req.native_compact = true;
    assert_eq!(rpc_command_types(&omp(), &req), vec!["compact"]);
    // pi 没有这条命令，保持普通 prompt。
    assert_eq!(rpc_command_types(&pi(), &req), vec!["prompt"]);

    // 用户自定义的同名目录命令由 CLI 自己展开：文本一样，但没有标记，
    // 绝不能被改写成压缩命令（否则该命令永远执行不到）。
    req.native_compact = false;
    assert_eq!(rpc_command_types(&omp(), &req), vec!["prompt"]);

    // 带参数的 /compact 聚焦改动 同样是 CLI 的命令，不是宿主按钮。
    req.prompt = "/compact 聚焦改动".to_string();
    assert_eq!(rpc_command_types(&omp(), &req), vec!["prompt"]);
}

/// stdin 上除协商/状态等固定前缀外，本次下发的命令类型。
fn rpc_command_types(engine: &PiFamilyEngine, req: &SendRequest) -> Vec<String> {
    let built = engine.build_command(req, "fake-cli").unwrap();
    built
        .stdin_payload
        .as_deref()
        .unwrap()
        .lines()
        .filter_map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            let kind = value["type"].as_str().unwrap().to_string();
            matches!(kind.as_str(), "prompt" | "compact").then_some(kind)
        })
        .collect()
}

#[test]
fn omp_plan_capability_is_typed_and_pi_stays_unavailable() {
    assert_eq!(omp().supported_permissions(), ["auto", "bypass", "plan"]);
    assert_eq!(pi().supported_permissions(), ["auto"]);
    let crate::engine::plan_review::PlanApproval::Typed {
        review_kind,
        limitations,
        ..
    } = omp().plan_approval()
    else {
        panic!("omp plan approval must be Typed once the ACP adapter is wired");
    };
    assert_eq!(
        review_kind,
        crate::engine::plan_review::PlanReviewKind::NativeRequest
    );
    // 限制说明必须向用户讲清：无文本反馈载体、审批点不可恢复、仅新会话。
    assert!(limitations.contains("Refine"), "{limitations}");
    assert!(matches!(
        pi().plan_approval(),
        crate::engine::plan_review::PlanApproval::Unavailable { .. }
    ));
}

#[test]
fn acp_plan_requested_only_matches_explicit_plan() {
    assert!(acp_plan_requested(&plan_req(Some("plan"))));
    assert!(!acp_plan_requested(&plan_req(Some("auto"))));
    assert!(!acp_plan_requested(&plan_req(Some("bypass"))));
    assert!(!acp_plan_requested(&plan_req(None)));
}

#[test]
fn omp_plan_builds_the_acp_command_without_any_auto_approve_flag() {
    let mut req = plan_req(Some("plan"));
    req.model = Some("openai-codex/gpt-5.4".to_string());
    req.service_tier = Some("priority".to_string());
    let built = omp().build_command(&req, "fake-omp").unwrap();
    let args = argv_of(&built);
    // ACP 入口 flag（flag-tables.ts:123-127），stdin 由驱动接管。
    let mode = args.iter().position(|arg| arg == "--mode").expect("--mode");
    assert_eq!(args[mode + 1], "acp");
    // 自动批准参数绝不出现在计划命令行（PRD §5-OMP.5）。
    assert!(!args.contains(&"--plan-yolo".to_string()), "{args:?}");
    assert!(!args.contains(&"--plan-yolo-into".to_string()), "{args:?}");
    assert!(!args.contains(&"--auto-approve".to_string()), "{args:?}");
    // rpc-ui 的 ask 桥不属于 ACP 传输。
    assert!(!args.contains(&"--extension".to_string()), "{args:?}");
    // 模型/effort 走 ACP 配置协议，不在 argv 上重复（不降级 smol）。
    assert!(!args.contains(&"--model".to_string()), "{args:?}");
    assert!(!args.contains(&"--thinking".to_string()), "{args:?}");
    // service-tier 没有 ACP 等价物，保持启动 flag 且通过校验。
    let tier = args
        .iter()
        .position(|arg| arg == "--service-tier")
        .expect("--service-tier");
    assert_eq!(args[tier + 1], "priority");
    assert!(built.stdin_payload.is_none());
    assert!(!built.keep_stdin_open);
    // 非法 tier 与 rpc 路径同一校验。
    req.service_tier = Some("flex".to_string());
    assert!(omp().build_command(&req, "fake-omp").is_err());
}

#[test]
fn omp_plan_refuses_resume_and_computer_use_before_spawn() {
    // 恢复的会话没有可核验的人工等待点（planModeState 纯内存）。
    let mut req = plan_req(Some("plan"));
    req.session_id = Some("01JOLD".to_string());
    let error = omp().build_command(&req, "fake-omp").err().unwrap();
    assert!(error.contains("全新会话"), "{error}");
    // 操作电脑的 MCP 注入未在 ACP 传输验证。
    let mut req = plan_req(Some("plan"));
    req.computer_use = Some(true);
    assert!(omp().build_command(&req, "fake-omp").is_err());
    // auto/bypass 路径不受影响（回归护栏）。
    assert!(omp()
        .build_command(&plan_req(Some("auto")), "fake-omp")
        .is_ok());
}

#[test]
fn omp_plan_mounts_memory_and_restores_the_workspace_file() {
    // app_home 走 HOME（paths::home_dir 的 cfg(test) 分支），与其它
    // 改 HOME 的测试共用同一把锁。
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let home =
        std::env::temp_dir().join(format!("ccgui-next-omp-plan-home-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let previous_home = std::env::var_os("HOME");
    std::env::set_var("HOME", &home);
    let ws = std::env::temp_dir().join(format!("ccgui-next-omp-plan-ws-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&ws).unwrap();

    let mut req = plan_req(Some("plan"));
    req.workspace = ws.clone();
    req.memory_bot = Some("bot-1".to_string());
    let built = omp().build_command(&req, "fake-omp").unwrap();

    // 身份走环境变量（工作区文件被并发会话共用），文件里只有服务器条目。
    let envs: Vec<(String, Option<String>)> = built
        .command
        .as_std()
        .get_envs()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.map(|value| value.to_string_lossy().into_owned()),
            )
        })
        .collect();
    assert!(
        envs.iter().any(|(key, value)| {
            key == crate::memory::mcp::BOT_ENV && value.as_deref() == Some("bot-1")
        }),
        "{envs:?}"
    );
    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(ws.join(".omp").join("mcp.json")).unwrap())
            .unwrap();
    assert!(doc["mcpServers"][crate::memory::mcp::SERVER_NAME].is_object());

    // 回合结束由 omp_acp 驱动恢复；这里直接验证恢复账不残留。
    built.mcp_restore.unwrap().restore();
    assert!(!ws.join(".omp").join("mcp.json").exists());
    // Left pointing at the deleted dir, HOME broke later tests that read it.
    match previous_home {
        Some(previous) => std::env::set_var("HOME", previous),
        None => std::env::remove_var("HOME"),
    }
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn build_command_passes_effort_through() {
    let engine = omp();
    let req = SendRequest {
        session_id: None,
        prompt: "hi".into(),
        prompt_contributions: vec![],
        native_compact: false,
        images: vec![],
        workspace: std::path::PathBuf::from("/tmp"),
        model: None,
        effort: Some("ultra".into()),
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
    let built = engine.build_command(&req, "omp").unwrap();
    let args: Vec<String> = built
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert!(args.windows(2).any(|w| w == ["--thinking", "ultra"]));
}

#[test]
fn build_command_injects_set_thinking_level_in_rpc_mode() {
    let engine = omp();
    let req = SendRequest {
        session_id: Some("s1".into()),
        prompt: "hi".into(),
        prompt_contributions: vec![],
        native_compact: false,
        images: vec![],
        workspace: std::path::PathBuf::from("/tmp"),
        model: None,
        effort: Some("high".into()),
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
    let built = engine.build_command(&req, "omp").unwrap();
    let payload = built.stdin_payload.expect("rpc stdin payload");
    let commands: Vec<serde_json::Value> = payload
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid RPC command JSON"))
        .collect();
    assert_eq!(
        commands,
        vec![
            serde_json::json!({"id": "ccgui-negotiate", "type": "negotiate_protocol", "protocolVersion": 2}),
            serde_json::json!({"id": "ccgui-effort", "type": "set_thinking_level", "level": "high"}),
            serde_json::json!({"id": "ccgui-state", "type": "get_state"}),
            serde_json::json!({"id": "ccgui-prompt", "type": "prompt", "message": "hi"}),
        ]
    );
}

#[test]
fn omp_build_command_includes_bridge_extension() {
    let engine = omp();
    let req = SendRequest {
        session_id: None,
        prompt: "hi".into(),
        prompt_contributions: vec![],
        native_compact: false,
        images: vec![],
        workspace: std::path::PathBuf::from("/tmp"),
        model: None,
        effort: Some("high".into()),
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
    let built = engine.build_command(&req, "omp").unwrap();
    let args: Vec<String> = built
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert!(args
        .windows(2)
        .any(|w| w[0] == "--extension" && w[1].ends_with("ccgui-ask-bridge.ts")));
}

#[test]
fn invalid_plan_tier_must_not_leave_a_memory_server_in_the_workspace() {
    let home = ScratchHome::new();
    let mut req = plan_req(Some("plan"));
    req.workspace = home.dir.join("project");
    std::fs::create_dir_all(&req.workspace).unwrap();
    req.memory_bot = Some("fixture".to_owned());
    req.model = Some("openai-codex/model".to_owned());
    req.service_tier = Some("unsupported".to_owned());
    let result = omp().build_command(&req, "fake-omp");
    assert_eq!(result.err().unwrap(), "Invalid OMP OpenAI service tier");
    assert!(!req.workspace.join(".omp/mcp.json").exists());
}
