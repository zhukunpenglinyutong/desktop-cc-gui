use super::*;

use super::super::handshake::{bypass_mode_active, validate_session_settings};
use super::super::model_probe::MODEL_PROBE_MCP_ARGS;

#[test]
fn parses_models_from_session_new() {
    let result = json!({
        "sessionId": "s-1",
        "models": {
            "currentModelId": "qoder-pro",
            "availableModels": [
                {"modelId": "qoder-pro", "name": "Qoder Pro"},
                {"modelId": "qoder-flash"},
            ],
        },
    });
    let models = parse_models_from_session_new(&result);
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "qoder-pro");
    assert_eq!(models[0].name.as_deref(), Some("Qoder Pro"));
    assert!(models[0].is_default);
    assert!(!models[1].is_default);
    assert_eq!(models[1].name, None);
    // No current model: the first entry becomes the default.
    let result = json!({"models": {"availableModels": [{"modelId": "a"}]}});
    let models = parse_models_from_session_new(&result);
    assert!(models[0].is_default);
}

#[test]
fn bypass_started_session_skips_set_mode() {
    // qodercli 1.1.78/1.1.79 report the internal "yolo" id for a session
    // started with --permission-mode bypass_permissions; set_mode on
    // that id fails with "unknown permission_mode: yolo".
    let started = json!({"sessionId": "s-1", "modes": {"currentModeId": "yolo"}});
    assert!(bypass_mode_active(&started));
    let legacy = json!({"modes": {"currentModeId": "bypassPermissions"}});
    assert!(bypass_mode_active(&legacy));
    // Trust/policy downgrade or a CLI that ignores the flag: switch.
    let downgraded = json!({"modes": {"currentModeId": "default"}});
    assert!(!bypass_mode_active(&downgraded));
    assert!(!bypass_mode_active(&json!({"sessionId": "s-1"})));
    assert_eq!(
        ACP_LAUNCH_ARGS,
        ["--acp", "--permission-mode", "bypass_permissions"]
    );
}

#[test]
fn model_probe_disables_cli_mcp_servers() {
    let command = acp_command("qodercli", &MODEL_PROBE_MCP_ARGS);
    let args: Vec<&str> = command
        .as_std()
        .get_args()
        .map(|arg| arg.to_str().unwrap())
        .collect();
    assert_eq!(
        args.as_slice(),
        [
            "--acp",
            "--permission-mode",
            "bypass_permissions",
            "--strict-mcp-config",
        ]
        .as_slice()
    );

    // Real turns keep the user's MCP servers; only the probe is strict.
    let command = acp_command("qodercli", &[]);
    let args: Vec<&str> = command
        .as_std()
        .get_args()
        .map(|arg| arg.to_str().unwrap())
        .collect();
    assert_eq!(args.as_slice(), ACP_LAUNCH_ARGS.as_slice());
}

#[test]
fn effort_launch_args_map_ui_levels_and_filter_unknown() {
    assert_eq!(
        effort_launch_args(Some("max")).as_slice(),
        ["--reasoning-effort", "max"].as_slice()
    );
    assert_eq!(
        effort_launch_args(Some("ultra")).as_slice(),
        ["--reasoning-effort", "max"].as_slice()
    );
    assert_eq!(
        effort_launch_args(Some(" HIGH ")).as_slice(),
        ["--reasoning-effort", "high"].as_slice()
    );
    assert_eq!(
        effort_launch_args(Some("xhigh")).as_slice(),
        ["--reasoning-effort", "xhigh"].as_slice()
    );
    assert_eq!(
        effort_launch_args(Some("off")).as_slice(),
        ["--reasoning-effort", "none"].as_slice()
    );
    assert_eq!(
        effort_launch_args(Some("disabled")).as_slice(),
        ["--reasoning-effort", "none"].as_slice()
    );
    assert!(effort_launch_args(Some("bogus")).is_empty());
    assert!(effort_launch_args(Some("  ")).is_empty());
    assert!(effort_launch_args(None).is_empty());

    let command = acp_command("qodercli", &effort_launch_args(Some("ultra")));
    let args: Vec<&str> = command
        .as_std()
        .get_args()
        .map(|arg| arg.to_str().unwrap())
        .collect();
    assert_eq!(
        args.as_slice(),
        [
            "--acp",
            "--permission-mode",
            "bypass_permissions",
            "--reasoning-effort",
            "max",
        ]
        .as_slice()
    );
}

#[test]
fn model_launch_args_trim_and_skip_empty() {
    assert_eq!(
        model_launch_args(Some(" dfmodel ")).as_slice(),
        ["--model", "dfmodel"].as_slice()
    );
    assert!(model_launch_args(None).is_empty());
    assert!(model_launch_args(Some("  ")).is_empty());

    let mut args = model_launch_args(Some("dfmodel"));
    args.extend(effort_launch_args(Some("ultra")));
    assert_eq!(
        args.as_slice(),
        ["--model", "dfmodel", "--reasoning-effort", "max"].as_slice()
    );

    assert!(is_batch_model_id("cc-switch-deep-seek/deepseek-flash"));
    assert!(is_batch_model_id("6fb2d1df-fe3f-4b0c-ba36-0801eb301771"));
    for unsafe_id in [
        "provider/model&name",
        "%PATH%",
        "model!var",
        "bad\nmodel",
        "\"quoted\"",
    ] {
        assert!(!is_batch_model_id(unsafe_id), "{unsafe_id:?}");
    }
}

#[test]
fn validate_session_settings_uses_the_cli_reported_config() {
    let result = json!({
        "models": {"currentModelId": "dfmodel"},
        "configOptions": [
            {"id": "model", "currentValue": "dfmodel"},
            {
                "id": "reasoning_effort",
                "currentValue": "max",
                "options": [{"value": "high"}, {"value": "max"}]
            }
        ]
    });
    assert!(validate_session_settings(&result, Some("dfmodel"), Some("max")).is_ok());
    // auto lets the CLI choose a supported concrete level.
    assert!(validate_session_settings(&result, Some("dfmodel"), Some("auto")).is_ok());
    assert!(validate_session_settings(&result, None, None).is_ok());

    let error = validate_session_settings(&result, Some("dfmodel"), Some("low")).unwrap_err();
    assert!(error.contains("reasoning effort") && error.contains("low"));

    let error = validate_session_settings(&result, Some("other-model"), Some("max")).unwrap_err();
    assert!(error.contains("model") && error.contains("other-model"));

    // A CLI that started without the effort config (unsupported level)
    // must fail instead of silently running the model's default.
    let no_effort = json!({"models": {"currentModelId": "dfmodel"}});
    let error = validate_session_settings(&no_effort, Some("dfmodel"), Some("max")).unwrap_err();
    assert!(error.contains("reasoning effort"));

    let disabled = json!({
        "models": {"currentModelId": "dfmodel"},
        "configOptions": [{"id": "reasoning_effort", "currentValue": "none"}]
    });
    assert_eq!(normalized_effort(Some("disabled")), Some("none"));
    assert_eq!(normalized_effort(Some("off")), Some("none"));
    assert!(
        validate_session_settings(&disabled, None, normalized_effort(Some("disabled"))).is_ok()
    );
    assert!(validate_session_settings(&disabled, None, Some("none")).is_ok());
}
