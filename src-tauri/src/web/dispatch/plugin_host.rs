use super::Route::PluginHost;
use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginHostArgs {
    plugin_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginUsageQueryArgs {
    plugin_id: String,
    query: crate::usage_stats::QueryRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginLimitsArgs {
    plugin_id: String,
    providers: Option<Vec<String>>,
    refresh: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginEngineArgs {
    plugin_id: String,
    engine: String,
    workspace: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginCatalogArgs {
    plugin_id: String,
    workspace: Option<String>,
    #[serde(default)]
    refresh_providers: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    ListEngines,
    ListEngineModels,
    ModelCatalog,
    UsageQuery,
    UsageSources,
    UsageRefresh,
    UsageRescan,
    UsagePrices,
    UsageUpdatePrices,
    LimitsGet,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("plugin_list_engines", PluginHost(Action::ListEngines)),
    (
        "plugin_list_engine_models",
        PluginHost(Action::ListEngineModels),
    ),
    ("plugin_model_catalog", PluginHost(Action::ModelCatalog)),
    ("plugin_usage_query", PluginHost(Action::UsageQuery)),
    ("plugin_usage_sources", PluginHost(Action::UsageSources)),
    ("plugin_usage_refresh", PluginHost(Action::UsageRefresh)),
    ("plugin_usage_rescan", PluginHost(Action::UsageRescan)),
    ("plugin_usage_prices", PluginHost(Action::UsagePrices)),
    (
        "plugin_usage_update_prices",
        PluginHost(Action::UsageUpdatePrices),
    ),
    ("plugin_limits_get", PluginHost(Action::LimitsGet)),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        // Plugin model discovery is safe for remote hosts: the desktop that
        // owns the engines performs the authoritative probes and re-checks
        // host:models. Window control remains desktop-Tauri only.
        Action::ListEngines => {
            let a: PluginHostArgs = parse_args(&raw)?;
            ser(crate::plugin_host::plugin_list_engines(a.plugin_id).await)
        }
        Action::ListEngineModels => {
            let a: PluginEngineArgs = parse_args(&raw)?;
            ser(crate::plugin_host::plugin_list_engine_models(
                app.state(),
                a.plugin_id,
                a.engine,
                a.workspace,
            )
            .await)
        }
        Action::ModelCatalog => {
            let a: PluginCatalogArgs = parse_args(&raw)?;
            ser(crate::plugin_host::plugin_model_catalog(
                app.state(),
                a.plugin_id,
                a.workspace,
                a.refresh_providers,
            )
            .await)
        }
        // Usage statistics & subscription limits: read-only data the desktop
        // computes; the remote client renders the same plugin, and every
        // call re-checks usage.read / limits.read in plugin_usage.
        Action::UsageQuery => {
            let a: PluginUsageQueryArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_usage_query(app.clone(), a.plugin_id, a.query).await)
        }
        Action::UsageSources => {
            let a: PluginHostArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_usage_sources(app.clone(), a.plugin_id).await)
        }
        Action::UsageRefresh => {
            let a: PluginHostArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_usage_refresh(app.clone(), a.plugin_id).await)
        }
        Action::UsageRescan => {
            let a: PluginHostArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_usage_rescan(app.clone(), a.plugin_id).await)
        }
        Action::UsagePrices => {
            let a: PluginHostArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_usage_prices(app.clone(), a.plugin_id).await)
        }
        Action::UsageUpdatePrices => {
            let a: PluginHostArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_usage_update_prices(app.clone(), a.plugin_id).await)
        }
        Action::LimitsGet => {
            let a: PluginLimitsArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_limits_get(a.plugin_id, a.providers, a.refresh).await)
        }
    }
}
