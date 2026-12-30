use super::*;

#[test]
fn pi_prompt_rides_the_rpc_prompt_command() {
    // pi 也走 rpc 模式(提问桥扩展需要):prompt 是 stdin NDJSON 命令的
    // message 字段,多行文本不再被 Windows 的 cmd.exe shim 截断。
    let mut request = req(None);
    request.prompt = "first line\nsecond line\n%PATH%".to_string();
    let built = pi_family::pi().build_command(&request, "fake-bin").unwrap();
    let args: Vec<String> = built
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert!(args.windows(2).any(|w| w == ["--mode", "rpc"]), "{args:?}");
    // The ask bridge extension rides along via --extension.
    let at = args
        .iter()
        .position(|a| a == "--extension")
        .expect("{args:?}");
    assert!(args[at + 1].ends_with("ccgui-ask-bridge.ts"), "{args:?}");
    assert!(!args.iter().any(|a| a.contains("first line")), "{args:?}");
    let payload = built.stdin_payload.expect("rpc prompt must ride stdin");
    let mut lines = payload.lines();
    // pi 只有 v1:没有 negotiate_protocol 前导。
    let state: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert_eq!(state["type"], "get_state");
    let prompt: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert_eq!(prompt["type"], "prompt");
    assert_eq!(prompt["message"], request.prompt);
    assert!(
        lines.next().is_none(),
        "unexpected extra command: {payload}"
    );
    // 末尾不得自带换行:writer 统一补 `\n`,自带会在 rpc stdin 上产生
    // 空行,pi 回一帧 `command:"parse"` 失败响应(parse 错误警告横幅)。
    assert!(
        !payload.ends_with('\n'),
        "writer appends the terminator: {payload:?}"
    );
    assert!(built.keep_stdin_open);
}

#[test]
fn omp_prompt_rides_the_rpc_prompt_command() {
    // rpc-ui 模式拒绝位置参数与 @file:prompt 是 stdin NDJSON 命令里的
    // message 字段,图片是命令里的 base64 payload,argv 只带协议 flags。
    // 图片走 prompt 命令的 base64 字段(load_image 覆盖),这里纯文本即可。
    let mut request = req(None);
    request.prompt = "first line\nsecond line".to_string();
    let built = pi_family::omp()
        .build_command(&request, "fake-bin")
        .unwrap();
    let args: Vec<String> = built
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert!(
        args.windows(2).any(|w| w == ["--mode", "rpc-ui"]),
        "{args:?}"
    );
    assert!(!args.contains(&"--print".to_string()), "{args:?}");
    assert!(!args.iter().any(|a| a.contains("first line")), "{args:?}");
    let payload = built.stdin_payload.expect("rpc prompt must ride stdin");
    let mut lines = payload.lines();
    assert!(lines.next().unwrap().contains("negotiate_protocol"));
    assert!(lines.next().unwrap().contains("get_state"));
    let prompt: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert_eq!(prompt["type"], "prompt");
    assert_eq!(prompt["message"], "first line\nsecond line");
    assert!(
        lines.next().is_none(),
        "unexpected extra command: {payload}"
    );
    // The question answer frames write back over this same stdin.
    assert!(built.keep_stdin_open);
}

#[test]
fn omp_fast_tier_is_explicit_and_independent_of_effort() {
    let mut request = req(None);
    request.model = Some("openai-codex/gpt-5.4".into());
    request.effort = Some("high".into());
    for tier in [None, Some("priority"), Some("default")] {
        request.service_tier = tier.map(str::to_string);
        let args = argv(&pi_family::omp(), &request);
        let actual = args
            .iter()
            .position(|a| a == "--service-tier")
            .map(|i| args[i + 1].as_str());
        assert_eq!(actual, tier);
        assert!(args.windows(2).any(|a| a == ["--thinking", "high"]));
    }
}

#[test]
fn omp_fast_tier_does_not_leak_to_other_models_or_pi() {
    let mut request = req(None);
    request.service_tier = Some("priority".into());
    for model in [
        None,
        Some("anthropic/claude"),
        Some("google/gemini"),
        Some("gpt-5.4"),
        Some("openai/"),
        Some("openai/gpt-5.4"),
        Some("openai-codex/"),
        Some("custom/gpt-5.4"),
    ] {
        request.model = model.map(str::to_string);
        assert!(!argv(&pi_family::omp(), &request)
            .iter()
            .any(|a| a == "--service-tier"));
    }
    request.model = Some("openai-codex/gpt-5.4".into());
    assert!(!argv(&pi_family::pi(), &request)
        .iter()
        .any(|a| a == "--service-tier"));
    assert!(argv(&pi_family::omp(), &request)
        .iter()
        .any(|a| a == "--service-tier"));
    request.service_tier = Some("invalid".into());
    assert!(pi_family::omp()
        .build_command(&request, "fake-bin")
        .is_err());
}

#[test]
fn omp_tier_settings_are_backward_compatible_and_roundtrip() {
    let mut settings: crate::settings::AppSettings = serde_json::from_str("{}").unwrap();
    assert_eq!(settings.omp_openai_service_tier, None);
    for tier in [Some("priority"), Some("default"), None] {
        settings.omp_openai_service_tier = tier.map(str::to_string);
        let encoded = serde_json::to_string(&settings).unwrap();
        let decoded: crate::settings::AppSettings = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.omp_openai_service_tier.as_deref(), tier);
    }
}
