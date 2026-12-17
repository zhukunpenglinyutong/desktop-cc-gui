use std::collections::BTreeMap;

use super::{run_probe, EngineModel};
use crate::engine::codex::{read_codex_catalog_text, resolve_codex_catalog_path};

/// Separates the stable channel id from the model slug in a picker id.
/// Control characters cannot appear in model names, so unlike a `/` prefix
/// this never truncates a legitimate `openai/gpt-5` slug when a channel is
/// also called `openai`.
pub(super) const CHANNEL_ID_SEPARATOR: char = '\u{1f}';

fn channel_model_id(provider_id: &str, slug: &str) -> String {
    format!("{provider_id}{CHANNEL_ID_SEPARATOR}{slug}")
}

fn split_channel_model_id(id: &str) -> Option<(&str, &str)> {
    id.split_once(CHANNEL_ID_SEPARATOR)
        .filter(|(channel, slug)| !channel.is_empty() && !slug.is_empty())
}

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
    /// Rows tagged with the channel name and a channel-scoped picker id.
    pub models: Vec<EngineModel>,
    /// The current channel's configured model, leading its own group.
    pub default: Option<EngineModel>,
    /// Picker id -> stable channel id. Every channel row keeps its channel
    /// explicitly here; launch-time resolution never guesses from `/`.
    pub sources: BTreeMap<String, String>,
}

pub(super) fn channel_catalogs() -> ChannelCatalog {
    let Ok(config) = crate::config::read_config() else {
        return ChannelCatalog::default();
    };
    let Some(section) = config.section("codex") else {
        return ChannelCatalog::default();
    };
    channel_catalogs_from_section(section, None)
}

/// Launch-time resolution only needs the channel this request will actually
/// use; never read every relay's catalog file just to prepare one send.
fn channel_catalogs_for(provider_id: Option<&str>) -> ChannelCatalog {
    let Some(provider_id) = provider_id else {
        return ChannelCatalog::default();
    };
    let Ok(config) = crate::config::read_config() else {
        return ChannelCatalog::default();
    };
    let Some(section) = config.section("codex") else {
        return ChannelCatalog::default();
    };
    channel_catalogs_from_section(section, Some(provider_id))
}

fn channel_catalogs_from_section(
    section: &crate::config::ProviderSection,
    only_provider: Option<&str>,
) -> ChannelCatalog {
    let mut result = ChannelCatalog::default();
    for (provider_id, provider) in &section.providers {
        if only_provider.is_some_and(|target| target != provider_id) {
            continue;
        }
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
            .and_then(|path| resolve_codex_catalog_path(path).ok())
            .and_then(|path| read_codex_catalog_text(&path).ok())
            .and_then(|text| parse_catalog_rows(&text).ok())
            .unwrap_or_default();
        let (models, sources) =
            build_channel_models(provider_id, &label, rows, configured);
        if models.is_empty() {
            continue;
        }
        if section.current.as_deref() == Some(provider_id.as_str()) {
            result.default = models.first().cloned();
        }
        result.sources.extend(sources);
        result.models.extend(models);
    }
    result
}

fn build_channel_models(
    provider_id: &str,
    label: &str,
    rows: Vec<CatalogRow>,
    configured: Option<&str>,
) -> (Vec<EngineModel>, BTreeMap<String, String>) {
    let mut sources = BTreeMap::new();
    let mut models: Vec<EngineModel> = rows
        .into_iter()
        .map(|row| {
            let id = channel_model_id(provider_id, &row.slug);
            sources.insert(id.clone(), provider_id.to_string());
            EngineModel {
                id,
                name: row.name.or_else(|| Some(row.slug.clone())),
                description: row.description,
                provider: label.to_string(),
                context_window: row.context_window,
            }
        })
        .collect();
    let Some(configured) = configured.map(str::trim).filter(|model| !model.is_empty()) else {
        return (models, sources);
    };
    let target = channel_model_id(provider_id, configured);
    match models.iter().position(|model| model.id == target) {
        Some(0) => {}
        Some(index) => {
            let entry = models.remove(index);
            models.insert(0, entry);
        }
        None => {
            sources.insert(target.clone(), provider_id.to_string());
            models.insert(
                0,
                EngineModel {
                    id: target,
                    name: Some(configured.to_string()),
                    description: None,
                    provider: label.to_string(),
                    context_window: None,
                },
            );
        }
    }
    (models, sources)
}

/// A picker id resolved back to the channel that must serve the request and
/// the exact model slug the CLI flag needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChannelSelection {
    pub channel: Option<String>,
    pub model: String,
}

fn resolve_selection_in(
    catalog: &ChannelCatalog,
    model: &str,
    effective_provider: Option<&str>,
) -> ChannelSelection {
    if let Some(channel) = catalog.sources.get(model) {
        let slug = split_channel_model_id(model)
            .map(|(_, slug)| slug.to_string())
            .unwrap_or_else(|| model.to_string());
        return ChannelSelection {
            channel: Some(channel.clone()),
            model: slug,
        };
    }
    // Selections saved before channel ids were carried separately used
    // `<channel>/<slug>`. Honor them only for that same channel and only for
    // a slug it actually serves, so a native `openai/gpt-5` model is not
    // truncated merely because a channel happens to be called `openai`.
    if let Some(provider) = effective_provider {
        if let Some(rest) = model
            .strip_prefix(provider)
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|rest| !rest.is_empty())
        {
            if catalog
                .sources
                .contains_key(&channel_model_id(provider, rest))
            {
                return ChannelSelection {
                    channel: Some(provider.to_string()),
                    model: rest.to_string(),
                };
            }
        }
    }
    ChannelSelection {
        channel: None,
        model: model.to_string(),
    }
}

/// The model flag value for a send, rejecting a picker id whose channel does
/// not match the channel this launch would actually use.
pub(crate) fn resolve_launch_model(
    model: &str,
    effective_provider: Option<&str>,
    custom_models: &[String],
) -> Result<String, String> {
    let catalog = channel_catalogs_for(effective_provider);
    resolve_launch_model_in(
        &catalog,
        model,
        effective_provider,
        custom_models,
    )
}

fn resolve_launch_model_in(
    catalog: &ChannelCatalog,
    model: &str,
    effective_provider: Option<&str>,
    custom_models: &[String],
) -> Result<String, String> {
    // A hand-entered custom model is opaque: `openai/gpt-5` is the model's
    // name, not an old `<channel>/<slug>` pick. Only values that are not
    // registered custom models may take the legacy migration path.
    let custom = custom_models.iter().any(|item| item == model);
    let selection = if custom {
        ChannelSelection {
            channel: None,
            model: model.to_string(),
        }
    } else {
        resolve_selection_in(catalog, model, effective_provider)
    };
    if !custom && selection.channel.is_none() {
        if let Some((channel, _)) = split_channel_model_id(model) {
            return Err(format!(
                "model {model} belongs to channel {channel}, which is not configured"
            ));
        }
    }
    if let Some(channel) = selection.channel.as_deref() {
        if effective_provider != Some(channel) {
            let used = effective_provider.unwrap_or("official config");
            return Err(format!(
                "model {model} belongs to channel {channel}, but this request would use {used}"
            ));
        }
    } else if !custom && effective_provider.is_some() {
        // A bare non-custom id on a relay is either a hand-typed model that
        // needs an explicit custom-models entry, or an official pick left
        // over from a stale source. Refuse instead of routing it to the relay.
        return Err(format!(
            "model {model} has no channel source for this relay request"
        ));
    }
    Ok(selection.model)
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
        let (models, sources) =
            build_channel_models("chan-1", "DeepSeek from Lab", rows, Some("beta"));
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, channel_model_id("chan-1", "beta"));
        assert_eq!(models[0].name.as_deref(), Some("Beta"));
        assert_eq!(models[0].provider, "DeepSeek from Lab");
        assert_eq!(models[1].id, channel_model_id("chan-1", "alpha"));
        assert_eq!(models[1].context_window, Some(1000));
        assert_eq!(sources.get(&models[0].id).map(String::as_str), Some("chan-1"));
    }

    #[test]
    fn channel_default_missing_from_catalog_is_added_first() {
        let rows = parse_catalog_rows(
            r#"{"models":[{"slug":"alpha","display_name":"Alpha","visibility":"list"}]}"#,
        )
        .unwrap();
        let (models, sources) = build_channel_models("chan-1", "Relay", rows, Some("gamma"));
        assert_eq!(models[0].id, channel_model_id("chan-1", "gamma"));
        assert_eq!(models[0].name.as_deref(), Some("gamma"));
        assert_eq!(models.len(), 2);
        assert!(sources.contains_key(&models[0].id));
    }

    #[test]
    fn channel_rows_without_display_names_fall_back_to_the_full_slug() {
        let rows =
            parse_catalog_rows(r#"{"models":[{"slug":"org/model-a","visibility":"list"}]}"#)
                .unwrap();
        let (models, _) = build_channel_models("relay", "Relay", rows, None);
        assert_eq!(models[0].id, channel_model_id("relay", "org/model-a"));
        assert_eq!(models[0].name.as_deref(), Some("org/model-a"));
    }

    #[test]
    fn launch_catalog_reads_only_the_requested_channel() {
        let mut providers = serde_json::Map::new();
        providers.insert(
            "chan-a".into(),
            serde_json::json!({"name": "A", "model": "flash"}),
        );
        providers.insert(
            "chan-b".into(),
            serde_json::json!({"name": "B", "model": "beta"}),
        );
        let section = crate::config::ProviderSection {
            providers,
            current: Some("chan-a".into()),
            disabled_from: None,
        };

        let only_a = channel_catalogs_from_section(&section, Some("chan-a"));
        assert!(only_a
            .models
            .iter()
            .all(|model| model.id.starts_with("chan-a\u{1f}")));
        assert_eq!(
            only_a.sources.get("chan-a\u{1f}flash").map(String::as_str),
            Some("chan-a")
        );
        assert!(!only_a.sources.contains_key("chan-b\u{1f}beta"));

        let all = channel_catalogs_from_section(&section, None);
        assert!(all.sources.contains_key("chan-b\u{1f}beta"));
    }

    #[test]
    fn channel_ids_keep_slash_models_and_official_rows_intact() {
        let rows = parse_catalog_rows(
            r#"{"models":[{"slug":"gpt-5","display_name":"GPT-5","visibility":"list"}]}"#,
        )
        .unwrap();
        let (models, sources) = build_channel_models("openai", "Relay", rows, None);
        let mut catalog = ChannelCatalog {
            models,
            default: None,
            sources,
        };
        assert_eq!(
            catalog.models[0].id,
            format!("openai{CHANNEL_ID_SEPARATOR}gpt-5")
        );
        // The native official slug literally named `openai/gpt-5` is not a
        // channel pick: no source entry means no strip.
        assert_eq!(
            resolve_selection_in(&catalog, "openai/gpt-5", None),
            ChannelSelection {
                channel: None,
                model: "openai/gpt-5".into()
            }
        );
        let picker_id = catalog.models[0].id.clone();
        assert_eq!(
            resolve_selection_in(&catalog, &picker_id, Some("openai")),
            ChannelSelection {
                channel: Some("openai".into()),
                model: "gpt-5".into()
            }
        );
        // A saved first-iteration id still resolves for the same channel.
        assert_eq!(
            resolve_selection_in(&catalog, "openai/gpt-5", Some("openai")),
            ChannelSelection {
                channel: Some("openai".into()),
                model: "gpt-5".into()
            }
        );
        catalog.default = Some(catalog.models[0].clone());
        assert_eq!(catalog.default.as_ref().map(|m| m.id.as_str()), Some(picker_id.as_str()));

        // A hand-entered custom model keeps its full name. Only a value that
        // is not registered as custom may be read as the legacy
        // `<channel>/<slug>` spelling.
        let custom = vec!["openai/gpt-5".to_string()];
        assert_eq!(
            resolve_launch_model_in(&catalog, "openai/gpt-5", Some("openai"), &custom).unwrap(),
            "openai/gpt-5"
        );
        assert_eq!(
            resolve_launch_model_in(&catalog, "openai/gpt-5", Some("openai"), &[]).unwrap(),
            "gpt-5"
        );
    }

    #[test]
    fn launch_model_rejects_a_channel_mismatch() {
        let rows = parse_catalog_rows(
            r#"{"models":[{"slug":"flash","display_name":"Flash","visibility":"list"}]}"#,
        )
        .unwrap();
        let (models, sources) = build_channel_models("chan-b", "B", rows, None);
        let catalog = ChannelCatalog {
            models,
            default: None,
            sources,
        };
        let picker_id = catalog.models[0].id.clone();
        let selection = resolve_selection_in(&catalog, &picker_id, Some("chan-a"));
        assert_eq!(selection.channel.as_deref(), Some("chan-b"));
        assert_eq!(selection.model, "flash");
        assert_eq!(
            resolve_launch_model_in(&catalog, &picker_id, Some("chan-b"), &[]).unwrap(),
            "flash"
        );
        assert!(resolve_launch_model_in(&catalog, &picker_id, Some("chan-a"), &[]).is_err());
        assert!(resolve_launch_model_in(&catalog, "gone\u{1f}flash", None, &[]).is_err());
    }

    #[test]
    fn bare_model_on_a_relay_is_rejected_unless_registered_custom() {
        let rows =
            parse_catalog_rows(r#"{"models":[{"slug":"flash","visibility":"list"}]}"#)
                .unwrap();
        let (models, sources) = build_channel_models("chan-a", "A", rows, None);
        let catalog = ChannelCatalog {
            models,
            default: None,
            sources,
        };
        assert!(resolve_launch_model_in(&catalog, "flash", Some("chan-a"), &[]).is_err());
        assert_eq!(
            resolve_launch_model_in(
                &catalog,
                "flash",
                Some("chan-a"),
                &["flash".to_string()]
            )
            .unwrap(),
            "flash"
        );
        assert_eq!(
            resolve_launch_model_in(&catalog, "flash", None, &[]).unwrap(),
            "flash"
        );
    }
}
