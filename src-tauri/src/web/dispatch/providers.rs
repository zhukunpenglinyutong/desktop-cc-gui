use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EngineIdArgs {
    engine: String,
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpsertProviderArgs {
    engine: String,
    id: String,
    json: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReorderProvidersArgs {
    engine: String,
    ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetEngineEnabledArgs {
    engine: String,
    enabled: bool,
}

routes! {
    Providers(app);

    // config
    get_cli_config => ser(crate::config::get_cli_config()),
    upsert_provider(a: UpsertProviderArgs) =>
        ser(crate::config::upsert_provider(app.state(), a.engine, a.id, a.json)),
    delete_provider(a: EngineIdArgs) =>
        ser(crate::config::delete_provider(app.state(), a.engine, a.id)),
    set_current_provider(a: EngineIdArgs) =>
        ser(crate::config::set_current_provider(app.state(), a.engine, a.id)),
    reorder_providers(a: ReorderProvidersArgs) =>
        ser(crate::config::reorder_providers(app.state(), a.engine, a.ids)),
    set_engine_enabled(a: SetEngineEnabledArgs) =>
        ser(crate::config::set_engine_enabled(app.state(), a.engine, a.enabled)),
}
