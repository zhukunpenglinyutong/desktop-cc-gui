use super::*;

#[test]
fn unsupported_mode_falls_back_to_first_supported() {
    // codex/omp/dsh 的 typed 计划适配器已接通:plan 不再回退 auto。
    let codex = codex::CodexEngine;
    assert_eq!(codex.resolve_permission(Some("plan")), "plan");
    assert_eq!(codex.resolve_permission(Some("manual")), "manual");
    assert_eq!(codex.resolve_permission(None), "auto");
    assert_eq!(pi_family::omp().resolve_permission(Some("plan")), "plan");
    assert_eq!(dsh::DshEngine.resolve_permission(Some("plan")), "plan");
    // 未接通引擎保持回退(门禁 ensure_plan_approval 先拒绝显式 plan,
    // 回退只是防御层)。
    assert_eq!(pi_family::pi().resolve_permission(Some("plan")), "auto");
    let grok = grok::GrokEngine;
    assert_eq!(grok.resolve_permission(Some("auto")), "bypass");
    assert_eq!(grok.resolve_permission(Some("plan")), "bypass");
}

#[test]
fn claude_maps_modes_to_permission_flags() {
    let e = claude::ClaudeEngine::new();
    let auto = argv(&e, &req(Some("auto")));
    assert!(auto.contains(&"--permission-mode".to_string()));
    assert!(auto.contains(&"acceptEdits".to_string()));
    assert!(!auto.contains(&"--dangerously-skip-permissions".to_string()));
    // Headless cannot prompt: auto pre-approves the read-only network
    // tools acceptEdits does not cover, or every web call is denied.
    assert!(auto
        .windows(3)
        .any(|w| w == ["--allowedTools", "WebSearch", "WebFetch"]));

    let manual = argv(&e, &req(Some("manual")));
    assert!(manual.contains(&"default".to_string()));
    assert!(!manual.contains(&"--allowedTools".to_string()));

    let plan = argv(&e, &req(Some("plan")));
    assert!(plan.contains(&"plan".to_string()));

    let bypass = argv(&e, &req(Some("bypass")));
    assert!(bypass.contains(&"--dangerously-skip-permissions".to_string()));
    assert!(!bypass.contains(&"--permission-mode".to_string()));
}

#[test]
fn codex_maps_modes_to_sandbox_flags() {
    let e = codex::CodexEngine;
    let auto = argv(&e, &req(Some("auto")));
    assert!(auto.contains(&"sandbox_mode=\"workspace-write\"".to_string()));
    assert!(!auto.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));

    let manual = argv(&e, &req(Some("manual")));
    assert!(manual.contains(&"sandbox_mode=\"read-only\"".to_string()));

    let bypass = argv(&e, &req(Some("bypass")));
    assert!(bypass.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
}

#[test]
fn codex_resume_avoids_unsupported_sandbox_flag() {
    // `codex exec resume` rejects --sandbox (clap exit 2); the sandbox must
    // travel via -c sandbox_mode on both fresh and resumed sessions.
    let e = codex::CodexEngine;
    let mut resume = req(Some("manual"));
    resume.session_id = Some("00000000-0000-0000-0000-000000000000".to_string());
    let args = argv(&e, &resume);
    assert!(args.contains(&"resume".to_string()));
    assert!(!args.contains(&"--sandbox".to_string()));
    assert!(args.contains(&"sandbox_mode=\"read-only\"".to_string()));

    let fresh = argv(&e, &req(Some("auto")));
    assert!(!fresh.contains(&"--sandbox".to_string()));
    assert!(fresh.contains(&"sandbox_mode=\"workspace-write\"".to_string()));
}

#[test]
fn codex_prompt_goes_through_stdin_not_argv() {
    // Windows resolves npm codex to a `.cmd` shim spawned via `cmd /c`;
    // cmd.exe cuts a multiline argument at the first newline, so only line
    // 1 ever reached the model. The prompt must ride stdin (`-`) verbatim.
    let e = codex::CodexEngine;
    let mut request = req(Some("auto"));
    request.prompt = "first line\nmodel = \"gpt-5\"\n%PATH%".to_string();
    let built = e.build_command(&request, "fake-bin").unwrap();
    let args: Vec<String> = built
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert!(args.contains(&"-".to_string()));
    assert!(!args.iter().any(|a| a.contains("first line")));
    assert_eq!(
        built.stdin_payload.as_deref(),
        Some(request.prompt.as_str())
    );

    let mut resume = req(Some("auto"));
    resume.session_id = Some("00000000-0000-0000-0000-000000000000".to_string());
    let built = e.build_command(&resume, "fake-bin").unwrap();
    let args: Vec<String> = built
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert!(args.contains(&"-".to_string()));
    assert_eq!(built.stdin_payload.as_deref(), Some("hi"));
}

#[test]
fn kimi_prompt_mode_never_combines_interactive_permission_flags() {
    let e = kimi::KimiEngine;
    let auto = argv(&e, &req(Some("auto")));
    assert!(!auto.contains(&"--yolo".to_string()));
    assert!(!auto.contains(&"--plan".to_string()));

    assert!(e.build_command(&req(Some("plan")), "kimi").is_err());

    let bypass = argv(&e, &req(Some("bypass")));
    assert!(!bypass.contains(&"--yolo".to_string()));
    assert!(!bypass.contains(&"--auto".to_string()));

    // Manual is unsupported: falls back to auto (no flags).
    let manual = argv(&e, &req(Some("manual")));
    assert!(!manual.contains(&"--yolo".to_string()));
    assert!(!manual.contains(&"--plan".to_string()));
}

#[test]
fn plan_capability_matrix_matches_the_adapter_evidence() {
    // 能力矩阵(验收规格 §2 末行断言的新形态):适配器已接通的引擎声明
    // Typed(reviewKind 与协议生命周期一致),门禁放行 plan;未接通的
    // 保持 fail-closed,显式 plan 请求在构建命令与 spawn 之前受控拒绝,
    // 禁止降级 auto/bypass。各引擎适配器的细节断言(命令行/帧/正文)
    // 在各自模块的测试里,这里只锁矩阵与门禁。
    let typed: Vec<(Box<dyn Engine>, plan_review::PlanReviewKind)> = vec![
        (
            Box::new(pi_family::omp()),
            plan_review::PlanReviewKind::NativeRequest,
        ),
        (
            Box::new(codex::CodexEngine),
            plan_review::PlanReviewKind::NextTurn,
        ),
        (
            Box::new(dsh::DshEngine),
            plan_review::PlanReviewKind::NativeRequest,
        ),
    ];
    for (engine, kind) in typed {
        let id = engine.id().to_string();
        match engine.plan_approval() {
            PlanApproval::Typed { review_kind, .. } => assert_eq!(review_kind, kind, "{id}"),
            other => panic!("{id} must be Typed, got {other:?}"),
        }
        assert!(
            engine.supported_permissions().contains(&"plan"),
            "{id} picker must offer plan"
        );
        assert!(
            ensure_plan_approval(&id, engine.as_ref(), Some("plan")).is_ok(),
            "{id} plan request must pass the gate"
        );
        assert!(ensure_plan_approval(&id, engine.as_ref(), Some("auto")).is_ok());
    }

    let unavailable: Vec<Box<dyn Engine>> = vec![
        Box::new(pi_family::pi()),
        Box::new(grok::GrokEngine),
        Box::new(qoder::QoderEngine::new(qoder::QoderDistribution::Global)),
        Box::new(qoder::QoderEngine::new(qoder::QoderDistribution::Cn)),
    ];
    for engine in unavailable {
        let id = engine.id().to_string();
        assert!(
            matches!(engine.plan_approval(), PlanApproval::Unavailable { .. }),
            "{id} must stay fail-closed until its adapter is proven"
        );
        assert!(
            !engine.supported_permissions().contains(&"plan"),
            "{id} picker must not offer plan"
        );
        let refusal = ensure_plan_approval(&id, engine.as_ref(), Some("plan"));
        let Err(message) = refusal else {
            panic!("{id} plan request must be refused before spawn");
        };
        assert!(
            message.contains("cannot run a human-approved plan"),
            "{message}"
        );
        assert!(ensure_plan_approval(&id, engine.as_ref(), Some("auto")).is_ok());
    }

    // omp 计划会话的真实入口是 ACP 传输(--mode acp),不是自动批准的
    // --plan-yolo;细节断言见 pi_family::tests。
    let mut plan_req = req(Some("plan"));
    plan_req.model = Some("openai-codex/gpt-5.4".into());
    let plan = argv(&pi_family::omp(), &plan_req);
    assert!(plan.contains(&"--mode".to_string()));
    assert!(!plan.contains(&"--plan-yolo".to_string()));
    assert!(!plan.contains(&"--plan-yolo-into".to_string()));
    assert!(!plan.contains(&"--auto-approve".to_string()));

    // auto/bypass 路径不受计划门禁影响:模型原样传递,不强制降级。
    let mut auto_req = req(Some("auto"));
    auto_req.model = Some("openai-codex/gpt-5.4".into());
    let auto = argv(&pi_family::omp(), &auto_req);
    let pin = auto
        .iter()
        .position(|a| a == "--model")
        .expect("model flag");
    assert_eq!(auto[pin + 1], "openai-codex/gpt-5.4");
    assert!(!auto.contains(&"--auto-approve".to_string()));
    let bypass = argv(&pi_family::omp(), &req(Some("bypass")));
    assert!(bypass.contains(&"--auto-approve".to_string()));
    assert!(!bypass.contains(&"--plan-yolo".to_string()));

    // pi never receives approval flags either, whatever it is asked for.
    for mode in [Some("plan"), Some("bypass"), Some("manual")] {
        let args = argv(&pi_family::pi(), &req(mode));
        assert!(!args.contains(&"--plan-yolo".to_string()), "{args:?}");
        assert!(!args.contains(&"--auto-approve".to_string()), "{args:?}");
    }
}

#[test]
fn claude_passes_granted_dirs_as_add_dir() {
    let e = claude::ClaudeEngine::new();
    let mut r = req(Some("auto"));
    // Workspace itself, blanks and duplicates must not reach argv.
    r.additional_dirs = vec![
        "/data/shared".to_string(),
        "/tmp".to_string(),
        "   ".to_string(),
        "/data/shared".to_string(),
    ];
    let args = argv(&e, &r);
    let pairs: Vec<&[String]> = args.windows(2).filter(|w| w[0] == "--add-dir").collect();
    assert_eq!(pairs.len(), 1, "{args:?}");
    assert_eq!(pairs[0][1], "/data/shared");

    // Other engines have no equivalent flag: the field stays inert.
    let codex_args = argv(&codex::CodexEngine, &r);
    assert!(!codex_args.iter().any(|a| a == "--add-dir"));
}

#[test]
fn grok_always_approves_regardless_of_request() {
    let e = grok::GrokEngine;
    for mode in [
        Some("auto"),
        Some("manual"),
        Some("plan"),
        Some("bypass"),
        None,
    ] {
        assert!(argv(&e, &req(mode)).contains(&"--always-approve".to_string()));
    }
}
