use super::*;

use super::super::model_config::{strip_jsonc_comments, summarize_providers, MODELS_TEMPLATE_YAML};
use serde_json::Value;

#[test]
fn strips_jsonc_comments() {
    let input = "{\n  // line\n  \"a\": \"http://x\", /* block */ \"b\": 1\n}";
    let value: Value = serde_json::from_str(&strip_jsonc_comments(input)).unwrap();
    assert_eq!(value["a"], "http://x");
    assert_eq!(value["b"], 1);
}

#[test]
fn models_config_validate_and_summarize() {
    // pi: JSONC with comments.
    let json = "{\n  // relay\n  \"providers\": {\"r\": {\"baseUrl\": \"https://x/v1\", \"apiKey\": \"$K\", \"models\": [{\"id\": \"m1\"}]}}\n}";
    let value = validate_models_config_text("pi", json).unwrap();
    let summaries = summarize_providers(&value);
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].id, "r");
    assert_eq!(summaries[0].model_count, 1);
    assert!(summaries[0].has_api_key);
    assert!(
        validate_models_config_text("pi", "{\"providers\": {\"r\": {\"models\": [{}]}}}").is_err()
    );

    // omp: YAML.
    let yaml = "providers:\n  r:\n    baseUrl: https://x/v1\n    api: openai-completions\n    models:\n      - id: m1\n      - id: m2\n";
    let value = validate_models_config_text("omp", yaml).unwrap();
    let summaries = summarize_providers(&value);
    assert_eq!(summaries[0].model_count, 2);
    assert!(!summaries[0].has_api_key);
    assert!(validate_models_config_text("omp", "providers: [not-a-map]").is_err());
}

#[test]
fn models_config_read_write_roundtrip() {
    let dir = temp_dir("models");
    // Missing file: no text, template offered, nothing written.
    let read = read_models_config(&dir, "pi").unwrap();
    assert!(!read.file.exists);
    assert!(read.text.is_none());
    assert!(read.template.contains("providers"));

    write_models_config(&dir, "pi", "{\n  \"providers\": {}\n}\n").unwrap();
    let read = read_models_config(&dir, "pi").unwrap();
    assert!(read.file.exists);
    assert_eq!(read.file.format, "json");
    assert!(read.parse_error.is_none());

    // Corrupted file: read reports parse_error; invalid writes leave the
    // file untouched.
    std::fs::write(dir.join("models.json"), "{bad").unwrap();
    let read = read_models_config(&dir, "pi").unwrap();
    assert!(read.parse_error.is_some());
    assert!(write_models_config(&dir, "pi", "{also bad").is_err());
    assert_eq!(
        std::fs::read_to_string(dir.join("models.json")).unwrap(),
        "{bad"
    );

    // omp lands on models.yml.
    write_models_config(&dir, "omp", MODELS_TEMPLATE_YAML).unwrap();
    let read = read_models_config(&dir, "omp").unwrap();
    assert!(read.file.path.ends_with("models.yml"));
    assert_eq!(read.file.format, "yaml");
    assert_eq!(read.providers.len(), 1);
    assert_eq!(read.providers[0].id, "my-relay");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn model_shape_errors_include_provider_and_invalid_index() {
    for (engine, text) in [
        (
            "pi",
            r#"{"providers":{"demo":{"models":[{"id":"ok"},{}]}}}"#,
        ),
        (
            "omp",
            "providers:\n  demo:\n    models:\n      - id: ok\n      - id: 3\n",
        ),
    ] {
        assert_eq!(
            validate_models_config_text(engine, text).unwrap_err(),
            "[PI_FAMILY_MODELS_SHAPE] providers.demo.models[1] needs a string id"
        );
    }
}
