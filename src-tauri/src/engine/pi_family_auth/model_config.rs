use super::{atomic_write_private, CustomProviderSummary, ModelsConfigReadResult, ModelsFileInfo};
use serde_json::Value;
use std::path::PathBuf;

// ── custom providers: models.json (pi) / models.yml (omp) ──────────────────
//
// Deliberately different secrecy boundary from the credential stores:
// `apiKey` values here are the user's own config text (literal / `$ENV` /
// `!command`), so the raw file text IS returned for editing.

/// pi template (JSON with comments); omp gets the YAML equivalent below.
const MODELS_TEMPLATE_JSON: &str = r#"{
  "providers": {
    "my-relay": {
      "baseUrl": "https://your-relay.com/v1",
      // api type: openai-completions | openai-responses | anthropic-messages | google-generative-ai
      "api": "openai-responses",
      // prefer an env var reference; literal keys and !command (e.g. !op read 'op://vault/item') also work
      "apiKey": "$MY_RELAY_API_KEY",
      "models": [
        {
          "id": "grok-4.6",
          "name": "Grok 4.6 (relay)",
          "reasoning": true,
          "input": ["text", "image"],
          "contextWindow": 500000,
          "maxTokens": 500000
        }
      ]
    }
  }
}
"#;

pub(super) const MODELS_TEMPLATE_YAML: &str = r#"providers:
  my-relay:
    baseUrl: https://your-relay.com/v1
    # api type: openai-completions | openai-responses | anthropic-messages | google-generative-ai
    api: openai-completions
    # prefer an env var reference; literal keys also work
    apiKey: $MY_RELAY_API_KEY
    models:
      - id: grok-4.6
        name: Grok 4.6 (relay)
        reasoning: true
        input: [text, image]
        contextWindow: 500000
        maxTokens: 500000
"#;

fn models_config_path(agent: &std::path::Path, engine: &str) -> Result<PathBuf, String> {
    let file = match engine {
        "pi" => "models.json",
        "omp" => "models.yml",
        _ => {
            return Err(format!(
                "[PI_FAMILY_AUTH_ENGINE] unsupported engine: {engine}"
            ))
        }
    };
    Ok(agent.join(file))
}

/// Strip `//` and `/* */` comments outside string literals (JSONC → JSON).
/// Kept deliberately small; sufficient for hand-written config files.
pub(super) fn strip_jsonc_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(ch) = chars.next() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                out.push(ch);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next(); // consume '*'
                let mut prev = '\0';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Loose structural validation: parseable, `providers` is a map, each
/// provider's `models` items carry a string `id`. Unknown fields are accepted
/// and preserved (the raw user text is stored verbatim).
pub(crate) fn validate_models_config_text(engine: &str, text: &str) -> Result<Value, String> {
    let value: Value = if engine == "omp" {
        serde_yaml::from_str(text).map_err(|error| {
            format!("[PI_FAMILY_MODELS_INVALID] models.yml is not valid YAML: {error}")
        })?
    } else {
        let stripped = strip_jsonc_comments(text);
        serde_json::from_str(&stripped).map_err(|error| {
            format!("[PI_FAMILY_MODELS_INVALID] models.json is not valid JSON: {error}")
        })?
    };
    let root = value
        .as_object()
        .ok_or_else(|| "[PI_FAMILY_MODELS_SHAPE] root must be a mapping".to_string())?;
    if let Some(providers) = root.get("providers") {
        let providers = providers.as_object().ok_or_else(|| {
            "[PI_FAMILY_MODELS_SHAPE] providers must be a mapping (providerId → config)".to_string()
        })?;
        for (provider_id, provider) in providers {
            validate_provider_models(provider_id, provider)?;
        }
    }
    Ok(value)
}

fn validate_provider_models(provider_id: &str, provider: &Value) -> Result<(), String> {
    if !provider.is_object() {
        return Err(format!(
            "[PI_FAMILY_MODELS_SHAPE] providers.{provider_id} must be a mapping"
        ));
    }
    let Some(models) = provider.get("models") else {
        return Ok(());
    };
    let models = models.as_array().ok_or_else(|| {
        format!("[PI_FAMILY_MODELS_SHAPE] providers.{provider_id}.models must be a list")
    })?;
    for (index, model) in models.iter().enumerate() {
        let has_id = model.get("id").and_then(Value::as_str).is_some();
        if !has_id {
            return Err(format!(
                "[PI_FAMILY_MODELS_SHAPE] providers.{provider_id}.models[{index}] needs a string id"
            ));
        }
    }
    Ok(())
}

pub(super) fn summarize_providers(value: &Value) -> Vec<CustomProviderSummary> {
    let mut out = Vec::new();
    let Some(providers) = value.get("providers").and_then(Value::as_object) else {
        return out;
    };
    for (id, provider) in providers {
        let model_count = provider
            .get("models")
            .and_then(Value::as_array)
            .map(|models| models.len())
            .unwrap_or(0);
        let has_api_key = provider
            .get("apiKey")
            .and_then(Value::as_str)
            .map(|key| !key.trim().is_empty())
            .unwrap_or(false);
        out.push(CustomProviderSummary {
            id: id.clone(),
            name: provider
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string),
            base_url: provider
                .get("baseUrl")
                .and_then(Value::as_str)
                .map(str::to_string),
            api: provider
                .get("api")
                .and_then(Value::as_str)
                .map(str::to_string),
            model_count,
            has_api_key,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub(super) fn read_models_config(
    agent: &std::path::Path,
    engine: &str,
) -> Result<ModelsConfigReadResult, String> {
    let path = models_config_path(agent, engine)?;
    let (format, template) = if engine == "omp" {
        ("yaml", MODELS_TEMPLATE_YAML)
    } else {
        ("json", MODELS_TEMPLATE_JSON)
    };
    let file_info = |exists: bool| ModelsFileInfo {
        path: path.to_string_lossy().to_string(),
        format: format.to_string(),
        exists,
    };

    let text = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ModelsConfigReadResult {
                file: file_info(false),
                text: None,
                template: template.to_string(),
                providers: Vec::new(),
                parse_error: None,
            });
        }
        Err(error) => {
            return Err(format!(
                "[PI_FAMILY_MODELS_READ] read {}: {error}",
                path.display()
            ));
        }
    };

    if text.trim().is_empty() {
        return Ok(ModelsConfigReadResult {
            file: file_info(true),
            text: Some(text),
            template: template.to_string(),
            providers: Vec::new(),
            parse_error: None,
        });
    }

    match validate_models_config_text(engine, &text) {
        Ok(value) => Ok(ModelsConfigReadResult {
            file: file_info(true),
            text: Some(text),
            template: template.to_string(),
            providers: summarize_providers(&value),
            parse_error: None,
        }),
        Err(error) => Ok(ModelsConfigReadResult {
            file: file_info(true),
            text: Some(text),
            template: template.to_string(),
            providers: Vec::new(),
            parse_error: Some(error),
        }),
    }
}

pub(super) fn write_models_config(
    agent: &std::path::Path,
    engine: &str,
    text: &str,
) -> Result<(), String> {
    // Fail-closed: any validation error leaves the existing file untouched.
    validate_models_config_text(engine, text)?;
    let path = models_config_path(agent, engine)?;
    atomic_write_private(&path, text)
}
