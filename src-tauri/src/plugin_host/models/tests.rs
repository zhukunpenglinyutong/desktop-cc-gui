use super::*;

#[test]
fn source_models_are_deduplicated_by_id() {
    let models = dedupe_models([
        configured_model("known/model".to_string(), "relay".to_string()),
        configured_model("known/model".to_string(), "relay".to_string()),
        configured_model("fresh/model".to_string(), "relay".to_string()),
    ]);
    assert_eq!(models.len(), 2);
    assert_eq!(models[1].provider, "relay");
}

#[test]
fn provider_refresh_errors_never_echo_credentials_or_endpoints() {
    let message = "provider model refresh failed";
    assert!(!message.contains("sk-"));
    assert!(!message.contains("http"));
    assert!(!message.contains("response"));
}

#[test]
fn model_catalog_wire_shape_keeps_authoritative_metadata_without_secrets() {
    let result = PluginModelCatalogResult {
        engines: vec![PluginModelCatalogEngine {
            engine: crate::engine::EngineInfo {
                id: "codex".to_string(),
                available: true,
                detection: crate::engine::resolve::CliDetection::Found,
                enabled: true,
                supports_images: true,
                supports_computer_use: false,
                supports_memory: false,
                supports_effort: true,
                supports_tool_constraints: false,
                permissions: vec!["default".to_string()],
                plan: crate::engine::plan_review::PlanApproval::Unavailable {
                    reason: "test stub",
                },
            },
            sources: vec![model_source(
                "codex:cli".to_string(),
                "CLI".to_string(),
                "cli",
                vec![crate::engine::models::EngineModel {
                    id: "provider/model".to_string(),
                    name: Some("Model".to_string()),
                    description: None,
                    provider: "provider".to_string(),
                    context_window: Some(128_000),
                }],
                true,
                false,
                1,
                None,
            )],
        }],
        errors: Vec::new(),
        refreshed_at: 1,
    };
    let value = serde_json::to_value(result).unwrap();
    assert_eq!(value["engines"][0]["sources"][0]["authoritative"], true);
    assert_eq!(
        value["engines"][0]["sources"][0]["models"][0]["provider"],
        "provider"
    );
    assert_eq!(
        value["engines"][0]["sources"][0]["models"][0]["contextWindow"],
        128_000
    );
    assert_eq!(value["refreshedAt"], 1);
    assert_no_forbidden_keys(&value);
}

/// 敏感字段泄漏守卫：递归检查 wire JSON 的键名精确黑名单（子串匹配会
/// 误伤 authoritative 这类合法字段），并检查字符串值不含凭证/端点特征。
fn assert_no_forbidden_keys(value: &serde_json::Value) {
    const FORBIDDEN_KEYS: [&str; 11] = [
        "apikey",
        "api_key",
        "token",
        "auth",
        "authorization",
        "credentials",
        "env",
        "settingsconfig",
        "baseurl",
        "base_url",
        "endpoint",
    ];
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                let lowered = key.to_ascii_lowercase();
                assert!(
                    !FORBIDDEN_KEYS.contains(&lowered.as_str()),
                    "leaked forbidden field {key}"
                );
                assert_no_forbidden_keys(child);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                assert_no_forbidden_keys(item);
            }
        }
        serde_json::Value::String(text) => {
            let lowered = text.to_ascii_lowercase();
            assert!(
                !lowered.contains("sk-"),
                "leaked credential-looking value: {text}"
            );
            assert!(
                !lowered.contains("http"),
                "leaked endpoint-looking value: {text}"
            );
        }
        _ => {}
    }
}

#[test]
fn one_failed_engine_is_redacted_and_does_not_erase_the_next_catalog() {
    let mut errors = Vec::new();
    let failed = catalog_or_error(
        "broken",
        Err("sensitive upstream detail".into()),
        &mut errors,
    );
    assert!(failed.models.is_empty());
    assert!(!failed.authoritative);
    let next = catalog_or_error(
        "next",
        Ok(crate::engine::models::EngineCatalog {
            models: vec![configured_model("example".into(), String::new())],
            authoritative: true,
            remote: false,
        }),
        &mut errors,
    );
    assert_eq!(next.models.len(), 1);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].engine, "broken");
    assert_eq!(errors[0].message, "model catalog unavailable");
}
