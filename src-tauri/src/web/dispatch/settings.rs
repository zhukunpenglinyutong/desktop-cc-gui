use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HashArgs {
    hash: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportCcSwitchFromPathArgs {
    path: String,
    engine: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchProviderModelsArgs {
    base_url: String,
    #[serde(default)]
    api_key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetPromptSuggestionsArgs {
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSettingsArgs {
    settings: crate::settings::AppSettings,
}

// Preserve the original serde struct name in malformed request errors.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Args {
    workspace_id: String,
    engine: String,
}

routes! {
    Settings(app) async;

    // cc-switch interop
    check_cc_switch => ser(crate::cc_switch::check_cc_switch().await),
    dismiss_cc_switch(a: HashArgs) => ser(crate::cc_switch::dismiss_cc_switch(a.hash)),
    import_cc_switch(a: EngineArgs) =>
        ser(crate::cc_switch::import_cc_switch(app.state(), a.engine)),
    import_cc_switch_from_path(a: ImportCcSwitchFromPathArgs) =>
        ser(crate::cc_switch::import_cc_switch_from_path(app.state(), a.path, a.engine)),
    fetch_provider_models(a: FetchProviderModelsArgs) =>
        ser(crate::provider_models::fetch_provider_models(a.base_url, a.api_key).await),
    // settings
    get_app_settings => ser(crate::settings::get_app_settings()),
    set_workspace_default_engine(a: Args) =>
        ser(crate::settings::set_workspace_default_engine(app.clone(), a.workspace_id, a.engine)),
    set_prompt_suggestions(a: SetPromptSuggestionsArgs) =>
        ser(crate::settings::set_prompt_suggestions(app.clone(), a.enabled)),
    update_app_settings(a: UpdateSettingsArgs) =>
        ser(crate::settings::update_app_settings_merged(
            app.clone(),
            a.settings,
            Some(keep_desktop_owned_settings),
        )),
}
