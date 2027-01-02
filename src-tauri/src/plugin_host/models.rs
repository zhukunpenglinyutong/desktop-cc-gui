use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelSource {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub authoritative: bool,
    pub remote: bool,
    pub models: Vec<crate::engine::models::EngineModel>,
    pub refreshed_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelCatalogEngine {
    pub engine: crate::engine::EngineInfo,
    pub sources: Vec<PluginModelSource>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelCatalogError {
    pub engine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    pub message: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelCatalogResult {
    pub engines: Vec<PluginModelCatalogEngine>,
    pub errors: Vec<PluginModelCatalogError>,
    pub refreshed_at: u64,
}

fn configured_model(id: String, provider: String) -> crate::engine::models::EngineModel {
    let provider = if provider.is_empty() {
        id.split_once('/')
            .map(|(prefix, _)| prefix.to_string())
            .unwrap_or_default()
    } else {
        provider
    };
    crate::engine::models::EngineModel {
        id,
        name: None,
        description: None,
        provider,
        context_window: None,
    }
}

fn dedupe_models(
    models: impl IntoIterator<Item = crate::engine::models::EngineModel>,
) -> Vec<crate::engine::models::EngineModel> {
    let mut result = Vec::new();
    for model in models {
        if !model.id.trim().is_empty()
            && !result
                .iter()
                .any(|known: &crate::engine::models::EngineModel| known.id == model.id)
        {
            result.push(model);
        }
    }
    result
}

fn refreshed_at() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn model_source(
    id: String,
    name: String,
    kind: &'static str,
    models: Vec<crate::engine::models::EngineModel>,
    authoritative: bool,
    remote: bool,
    refreshed_at: u64,
    detail: Option<String>,
) -> PluginModelSource {
    PluginModelSource {
        id,
        name,
        kind,
        authoritative,
        remote,
        models: dedupe_models(models),
        refreshed_at,
        detail,
    }
}

/// Per-engine provider sources: configured models offline by default; a live
/// refresh happens only on explicit request and failures degrade to the
/// configured list plus a sanitized error — URLs, keys, and upstream error
/// text never cross the plugin boundary.
async fn provider_model_sources(
    engine_id: &str,
    section: &crate::config::ProviderSection,
    refresh_providers: bool,
    refreshed_at: u64,
    errors: &mut Vec<PluginModelCatalogError>,
) -> Vec<PluginModelSource> {
    let mut sources = Vec::new();
    for (provider_id, provider) in &section.providers {
        if provider_id == crate::config::LOCAL_PROVIDER_ID
            || provider_id == crate::config::DISABLED_PROVIDER_ID
        {
            continue;
        }
        let probe = crate::provider_files::safe_provider_probe_config(engine_id, provider);
        let mut provider_models = probe
            .configured_model
            .into_iter()
            .chain(probe.saved_models)
            .map(|id| configured_model(id, provider_id.clone()))
            .collect::<Vec<_>>();
        let mut detail = None;
        if refresh_providers {
            if let Some(base_url) = probe.base_url.filter(|value| !value.trim().is_empty()) {
                match crate::provider_models::fetch_provider_models_inner(
                    base_url,
                    probe.api_key.unwrap_or_default(),
                    Some(engine_id.to_string()),
                    probe.wire_protocol.clone(),
                )
                .await
                {
                    Ok(list) => {
                        provider_models = list
                            .models
                            .into_iter()
                            .map(|id| configured_model(id, provider_id.clone()))
                            .collect();
                    }
                    Err(_) => {
                        detail = Some(
                            "provider refresh failed; returning configured models".to_string(),
                        );
                        errors.push(PluginModelCatalogError {
                            engine: engine_id.to_string(),
                            source_id: Some(provider_id.clone()),
                            message: "provider model refresh failed",
                        });
                    }
                }
            } else {
                detail =
                    Some("no refresh endpoint configured; returning configured models".to_string());
            }
        }
        sources.push(model_source(
            provider_id.clone(),
            probe.name,
            "provider",
            provider_models,
            false,
            false,
            refreshed_at,
            detail,
        ));
    }
    sources
}

fn catalog_or_error(
    engine_id: &str,
    catalog: Result<crate::engine::models::EngineCatalog, String>,
    errors: &mut Vec<PluginModelCatalogError>,
) -> crate::engine::models::EngineCatalog {
    match catalog {
        Ok(catalog) => catalog,
        Err(_) => {
            errors.push(PluginModelCatalogError {
                engine: engine_id.to_string(),
                source_id: None,
                message: "model catalog unavailable",
            });
            crate::engine::models::EngineCatalog {
                models: Vec::new(),
                authoritative: false,
                remote: false,
            }
        }
    }
}

fn configured_sources(
    engine_id: &str,
    settings: &crate::settings::AppSettings,
    refreshed_at: u64,
    sources: &mut Vec<PluginModelSource>,
) {
    if let Some(model) = settings.default_models.get(engine_id) {
        sources.push(model_source(
            format!("{engine_id}:configured"),
            "Configured default".to_string(),
            "configured",
            vec![configured_model(model.clone(), String::new())],
            false,
            false,
            refreshed_at,
            None,
        ));
    }
    if let Some(models) = settings.custom_models.get(engine_id) {
        sources.push(model_source(
            format!("{engine_id}:custom"),
            "Custom models".to_string(),
            "custom",
            models
                .iter()
                .cloned()
                .map(|id| configured_model(id, String::new()))
                .collect(),
            false,
            false,
            refreshed_at,
            None,
        ));
    }
}

pub(super) async fn catalog(
    state: tauri::State<'_, crate::AppState>,
    workspace: Option<String>,
    refresh_providers: Option<bool>,
) -> Result<PluginModelCatalogResult, String> {
    let engines = crate::engine::list_engines().await?;
    let config = crate::config::read_config().unwrap_or_default();
    let settings = crate::settings::read_settings().unwrap_or_default();
    let refresh_providers = refresh_providers.unwrap_or(false);
    let refreshed_at = refreshed_at();
    let mut result = PluginModelCatalogResult {
        engines: Vec::with_capacity(engines.len()),
        errors: Vec::new(),
        refreshed_at,
    };

    // 停用 engines are skipped instead of asked: `list_engine_models` refuses
    // them now (it would run their CLI), and a refusal per engine here would
    // just fill the plugin's `errors` with noise for engines it cannot launch
    // anyway.
    for engine in engines.into_iter().filter(|engine| engine.enabled) {
        let engine_id = engine.id.clone();
        let catalog = crate::engine::models::list_engine_models(
            state.clone(),
            engine_id.clone(),
            workspace.clone(),
            None,
            None,
        )
        .await;
        let catalog = catalog_or_error(&engine_id, catalog, &mut result.errors);
        let remote = catalog.remote;
        let mut sources = vec![model_source(
            format!("{engine_id}:cli"),
            "CLI".to_string(),
            "cli",
            catalog.models,
            catalog.authoritative,
            remote,
            refreshed_at,
            None,
        )];

        if !remote {
            configured_sources(&engine_id, &settings, refreshed_at, &mut sources);
            if let Some(section) = config.section(&engine_id) {
                sources.extend(
                    provider_model_sources(
                        &engine_id,
                        section,
                        refresh_providers,
                        refreshed_at,
                        &mut result.errors,
                    )
                    .await,
                );
            }
        }
        result
            .engines
            .push(PluginModelCatalogEngine { engine, sources });
    }
    Ok(result)
}

#[cfg(test)]
mod tests;
