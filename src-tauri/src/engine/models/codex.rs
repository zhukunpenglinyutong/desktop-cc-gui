use super::{run_probe, EngineModel};

/// One row of a Codex model catalog. Both sources share this shape:
/// `codex debug models` output and the `model_catalog_json` files it reads.
struct CatalogRow {
    slug: String,
    name: Option<String>,
    description: Option<String>,
    context_window: Option<u64>,
}

fn parse_catalog_rows(stdout: &str) -> Result<Vec<CatalogRow>, String> {
    let value: serde_json::Value =
        serde_json::from_str(stdout).map_err(|e| format!("invalid codex models json: {e}"))?;
    let rows = value
        .get("models")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "codex models json has no models array".to_string())?;
    let mut models = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for row in rows {
        if row.get("visibility").and_then(serde_json::Value::as_str) != Some("list") {
            continue;
        }
        let Some(slug) = row.get("slug").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if slug.is_empty() || !seen.insert(slug.to_string()) {
            continue;
        }
        models.push(CatalogRow {
            slug: slug.to_string(),
            name: row
                .get("display_name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            description: row
                .get("description")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
            context_window: row
                .get("context_window")
                .and_then(serde_json::Value::as_u64),
        });
    }
    Ok(models)
}

/// Codex's active model from its own config: `$CODEX_HOME/config.toml`
/// (default ~/.codex). Channel overrides remain scoped to their child process.
pub(super) fn codex_config_model() -> Option<EngineModel> {
    let home = crate::engine::codex_home();
    let content = std::fs::read_to_string(home.join("config.toml")).ok()?;
    parse_codex_config_model(&content)
}

fn parse_codex_config_model(content: &str) -> Option<EngineModel> {
    let config: toml::Value = toml::from_str(content).ok()?;
    let model = config.get("model")?.as_str()?.trim().to_string();
    if model.is_empty() {
        return None;
    }
    Some(EngineModel {
        id: model,
        name: None,
        description: None,
        provider: "codex".to_string(),
        context_window: config
            .get("model_context_window")
            .and_then(toml::Value::as_integer)
            .filter(|window| *window > 0)
            .map(|window| window as u64),
    })
}

/// Behind a channel picker every app channel can name its own
/// `model_catalog_json` — the same file `codex debug models` reads for the
/// native config. The probe only ever sees the native config, so without
/// this each channel's rows landed in one unlabeled `codex` group and the
/// picker could not say which endpoint a model belongs to.
#[derive(Debug, Default)]
pub(super) struct ChannelCatalog {
    /// Rows tagged with the channel name and a `<provider id>/<slug>` id.
    pub models: Vec<EngineModel>,
    /// The current channel's configured model, leading its own group.
    pub default: Option<EngineModel>,
    /// Slugs the channels already serve, so the native catalog can skip the
    /// bare duplicates it would otherwise add next to them.
    pub covered: std::collections::HashSet<String>,
}

pub(super) fn channel_catalogs() -> ChannelCatalog {
    let mut result = ChannelCatalog::default();
    let Ok(config) = crate::config::read_config() else {
        return result;
    };
    let Some(section) = config.section("codex") else {
        return result;
    };
    for (provider_id, provider) in &section.providers {
        if provider_id == crate::config::DISABLED_PROVIDER_ID {
            continue;
        }
        let label = provider
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(provider_id)
            .to_string();
        let text = provider
            .pointer("/settingsConfig/config")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        // Keep parser diagnostics out of logs: the document can carry
        // credentials in headers or provider tables.
        let parsed = toml::from_str::<toml::Value>(text).ok();
        let configured = parsed
            .as_ref()
            .and_then(|config| config.get("model"))
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .or_else(|| {
                provider
                    .get("model")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|model| !model.is_empty())
            });
        let rows = parsed
            .as_ref()
            .and_then(|config| config.get("model_catalog_json"))
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| parse_catalog_rows(&text).ok())
            .unwrap_or_default();
        for row in &rows {
            result.covered.insert(row.slug.clone());
        }
        let models = build_channel_models(provider_id, &label, rows, configured);
        if models.is_empty() {
            continue;
        }
        if section.current.as_deref() == Some(provider_id.as_str()) {
            result.default = models.first().cloned();
        }
        result.models.extend(models);
    }
    result
}

/// `<provider id>/<catalog slug>` selector id. The channel id prefix is what
/// keeps two channels that serve the same slug apart in the picker.
fn channel_model_id(provider_id: &str, slug: &str) -> String {
    format!("{provider_id}/{slug}")
}

fn build_channel_models(
    provider_id: &str,
    label: &str,
    rows: Vec<CatalogRow>,
    configured: Option<&str>,
) -> Vec<EngineModel> {
    let mut models: Vec<EngineModel> = rows
        .into_iter()
        .map(|row| EngineModel {
            id: channel_model_id(provider_id, &row.slug),
            name: row.name,
            description: row.description,
            provider: label.to_string(),
            context_window: row.context_window,
        })
        .collect();
    let Some(configured) = configured.map(str::trim).filter(|model| !model.is_empty()) else {
        return models;
    };
    let target = channel_model_id(provider_id, configured);
    match models.iter().position(|model| model.id == target) {
        Some(0) => {}
        Some(index) => {
            let entry = models.remove(index);
            models.insert(0, entry);
        }
        None => models.insert(
            0,
            EngineModel {
                id: target,
                name: Some(configured.to_string()),
                description: None,
                provider: label.to_string(),
                context_window: None,
            },
        ),
    }
    models
}

/// Picker ids carry the channel id as a prefix; the CLI's model flag wants
/// the bare slug. Only known channel ids are stripped, so an id that really
/// contains "/" (OpenRouter-style relays) passes through untouched.
pub(crate) fn strip_channel_prefix(model: &str) -> String {
    let Ok(config) = crate::config::read_config() else {
        return model.to_string();
    };
    let Some(section) = config.section("codex") else {
        return model.to_string();
    };
    let ids: Vec<&str> = section.providers.keys().map(String::as_str).collect();
    strip_prefix_for_ids(model, &ids)
}

fn strip_prefix_for_ids(model: &str, ids: &[&str]) -> String {
    for id in ids {
        if let Some(rest) = model
            .strip_prefix(id)
            .and_then(|rest| rest.strip_prefix('/'))
        {
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
    }
    model.to_string()
}

/// `codex debug models` -> {"models":[{slug,display_name,visibility,
/// context_window,...}]}; `visibility: "list"` marks exactly the entries the
/// interactive picker offers ("hide" = internal/deprecated).
pub(super) async fn run_codex_debug_models(bin: &str) -> Result<Vec<EngineModel>, String> {
    parse_codex_models_json(&run_probe(bin, &["debug", "models"], "debug models").await?)
}

pub fn parse_codex_models_json(stdout: &str) -> Result<Vec<EngineModel>, String> {
    Ok(parse_catalog_rows(stdout)?
        .into_iter()
        .map(|row| EngineModel {
            id: row.slug,
            name: row.name,
            // The native picker never showed descriptions; keep that shape.
            description: None,
            provider: "codex".to_string(),
            context_window: row.context_window,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_explicit_one_million_context_from_native_config() {
        let model =
            parse_codex_config_model("model = 'large'\nmodel_context_window = 1000000").unwrap();
        assert_eq!(model.context_window, Some(1_000_000));
        assert_eq!(
            parse_codex_config_model("model = 'default'")
                .unwrap()
                .context_window,
            None
        );
    }

    #[test]
    fn codex_catalog_keeps_only_picker_visible_entries() {
        let stdout = r#"{"models":[
          {"slug":"gpt-5.6-sol","display_name":"GPT-5.6-Sol","visibility":"list","context_window":272000},
          {"slug":"gpt-daybreak-blue-latest","display_name":"Daybreak Blue","visibility":"hide","context_window":272000},
          {"slug":"gpt-5.5","display_name":"GPT-5.5","visibility":"list","context_window":272000},
          {"slug":"gpt-5.5","display_name":"GPT-5.5","visibility":"list","context_window":272000}
        ]}"#;
        let models = parse_codex_models_json(stdout).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gpt-5.6-sol");
        assert_eq!(models[0].name.as_deref(), Some("GPT-5.6-Sol"));
        assert_eq!(models[0].context_window, Some(272_000));
        assert_eq!(models[1].id, "gpt-5.5");
    }

    #[test]
    fn channel_models_carry_the_channel_and_lead_with_its_default() {
        let rows = parse_catalog_rows(
            r#"{"models":[
              {"slug":"alpha","display_name":"Alpha","visibility":"list","context_window":1000},
              {"slug":"beta","display_name":"Beta","description":"second","visibility":"list"}
            ]}"#,
        )
        .unwrap();
        let models = build_channel_models("chan-1", "DeepSeek from Lab", rows, Some("beta"));
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "chan-1/beta");
        assert_eq!(models[0].name.as_deref(), Some("Beta"));
        assert_eq!(models[0].provider, "DeepSeek from Lab");
        assert_eq!(models[1].id, "chan-1/alpha");
        assert_eq!(models[1].context_window, Some(1000));
    }

    #[test]
    fn channel_default_missing_from_catalog_is_added_first() {
        let rows = parse_catalog_rows(
            r#"{"models":[{"slug":"alpha","display_name":"Alpha","visibility":"list"}]}"#,
        )
        .unwrap();
        let models = build_channel_models("chan-1", "Relay", rows, Some("gamma"));
        assert_eq!(models[0].id, "chan-1/gamma");
        assert_eq!(models[0].name.as_deref(), Some("gamma"));
        assert_eq!(models.len(), 2);
    }

    #[test]
    fn strip_prefix_only_matches_known_channels() {
        assert_eq!(
            strip_prefix_for_ids("e7fc2826/deepseek-flash", &["e7fc2826"]),
            "deepseek-flash"
        );
        assert_eq!(
            strip_prefix_for_ids("openai/gpt-5", &["e7fc2826"]),
            "openai/gpt-5"
        );
        assert_eq!(
            strip_prefix_for_ids("e7fc2826/", &["e7fc2826"]),
            "e7fc2826/"
        );
        assert_eq!(
            strip_prefix_for_ids("deepseek-flash", &["e7fc2826"]),
            "deepseek-flash"
        );
    }
}
