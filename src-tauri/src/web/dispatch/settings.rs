use super::Route::Settings;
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
struct UpdateSettingsArgs {
    settings: crate::settings::AppSettings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    CheckCcSwitch,
    DismissCcSwitch,
    ImportCcSwitch,
    ImportCcSwitchFromPath,
    FetchProviderModels,
    GetAppSettings,
    SetWorkspaceDefaultEngine,
    UpdateAppSettings,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("check_cc_switch", Settings(Action::CheckCcSwitch)),
    ("dismiss_cc_switch", Settings(Action::DismissCcSwitch)),
    ("import_cc_switch", Settings(Action::ImportCcSwitch)),
    (
        "import_cc_switch_from_path",
        Settings(Action::ImportCcSwitchFromPath),
    ),
    (
        "fetch_provider_models",
        Settings(Action::FetchProviderModels),
    ),
    ("get_app_settings", Settings(Action::GetAppSettings)),
    (
        "set_workspace_default_engine",
        Settings(Action::SetWorkspaceDefaultEngine),
    ),
    ("update_app_settings", Settings(Action::UpdateAppSettings)),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        // cc-switch interop
        Action::CheckCcSwitch => ser(crate::cc_switch::check_cc_switch().await),
        Action::DismissCcSwitch => {
            let a: HashArgs = parse_args(&raw)?;
            ser(crate::cc_switch::dismiss_cc_switch(a.hash))
        }
        Action::ImportCcSwitch => {
            let a: EngineArgs = parse_args(&raw)?;
            ser(crate::cc_switch::import_cc_switch(app.state(), a.engine))
        }
        Action::ImportCcSwitchFromPath => {
            let a: ImportCcSwitchFromPathArgs = parse_args(&raw)?;
            ser(crate::cc_switch::import_cc_switch_from_path(
                app.state(),
                a.path,
                a.engine,
            ))
        }
        Action::FetchProviderModels => {
            let a: FetchProviderModelsArgs = parse_args(&raw)?;
            ser(crate::provider_models::fetch_provider_models(a.base_url, a.api_key).await)
        }
        // settings
        Action::GetAppSettings => ser(crate::settings::get_app_settings()),
        Action::SetWorkspaceDefaultEngine => {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                workspace_id: String,
                engine: String,
            }
            let a: Args = parse_args(&raw)?;
            ser(crate::settings::set_workspace_default_engine(
                app.clone(),
                a.workspace_id,
                a.engine,
            ))
        }
        Action::UpdateAppSettings => {
            let a: UpdateSettingsArgs = parse_args(&raw)?;
            ser(crate::settings::update_app_settings_merged(
                app.clone(),
                a.settings,
                Some(keep_desktop_owned_settings),
            ))
        }
    }
}
