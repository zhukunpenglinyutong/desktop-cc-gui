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

routes! {
    PluginHost(app) async;

    // Plugin model discovery is safe for remote hosts: the desktop that
    // owns the engines performs the authoritative probes and re-checks
    // host:models. Window control remains desktop-Tauri only.
    plugin_list_engines(a: PluginHostArgs) =>
        ser(crate::plugin_host::plugin_list_engines(a.plugin_id).await),
    plugin_list_engine_models(a: PluginEngineArgs) =>
        ser(crate::plugin_host::plugin_list_engine_models(
            app.state(),
            a.plugin_id,
            a.engine,
            a.workspace,
        )
        .await),
    plugin_model_catalog(a: PluginCatalogArgs) =>
        ser(crate::plugin_host::plugin_model_catalog(
            app.state(),
            a.plugin_id,
            a.workspace,
            a.refresh_providers,
        )
        .await),
    // Usage statistics & subscription limits: read-only data the desktop
    // computes; the remote client renders the same plugin, and every
    // call re-checks usage.read / limits.read in plugin_usage.
    plugin_usage_query(a: PluginUsageQueryArgs) =>
        ser(crate::plugin_usage::plugin_usage_query(app.clone(), a.plugin_id, a.query).await),
    plugin_usage_sources(a: PluginHostArgs) =>
        ser(crate::plugin_usage::plugin_usage_sources(app.clone(), a.plugin_id).await),
    plugin_usage_refresh(a: PluginHostArgs) =>
        ser(crate::plugin_usage::plugin_usage_refresh(app.clone(), a.plugin_id).await),
    plugin_usage_rescan(a: PluginHostArgs) =>
        ser(crate::plugin_usage::plugin_usage_rescan(app.clone(), a.plugin_id).await),
    plugin_usage_prices(a: PluginHostArgs) =>
        ser(crate::plugin_usage::plugin_usage_prices(app.clone(), a.plugin_id).await),
    plugin_usage_update_prices(a: PluginHostArgs) =>
        ser(crate::plugin_usage::plugin_usage_update_prices(app.clone(), a.plugin_id).await),
    plugin_limits_get(a: PluginLimitsArgs) =>
        ser(crate::plugin_usage::plugin_limits_get(a.plugin_id, a.providers, a.refresh).await),
}
