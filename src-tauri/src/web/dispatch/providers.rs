use super::Route::Providers;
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OfficialConfigWriteArgs {
    engine: String,
    files: Vec<crate::provider_files::OfficialConfigDraft>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    GetCliConfig,
    UpsertProvider,
    DeleteProvider,
    SetCurrentProvider,
    ProviderFilePaths,
    OfficialConfigRead,
    OfficialConfigWrite,
    ReorderProviders,
    SetEngineEnabled,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("get_cli_config", Providers(Action::GetCliConfig)),
    ("upsert_provider", Providers(Action::UpsertProvider)),
    ("delete_provider", Providers(Action::DeleteProvider)),
    (
        "set_current_provider",
        Providers(Action::SetCurrentProvider),
    ),
    ("provider_file_paths", Providers(Action::ProviderFilePaths)),
    (
        "official_config_read",
        Providers(Action::OfficialConfigRead),
    ),
    (
        "official_config_write",
        Providers(Action::OfficialConfigWrite),
    ),
    ("reorder_providers", Providers(Action::ReorderProviders)),
    ("set_engine_enabled", Providers(Action::SetEngineEnabled)),
];

pub(super) fn invoke(action: Action, app: &tauri::AppHandle, raw: Value) -> Result<Value, String> {
    match action {
        // config
        Action::GetCliConfig => ser(crate::config::get_cli_config()),
        Action::UpsertProvider => {
            let a: UpsertProviderArgs = parse_args(&raw)?;
            ser(crate::config::upsert_provider(
                app.state(),
                a.engine,
                a.id,
                a.json,
            ))
        }
        Action::DeleteProvider => {
            let a: EngineIdArgs = parse_args(&raw)?;
            ser(crate::config::delete_provider(app.state(), a.engine, a.id))
        }
        Action::SetCurrentProvider => {
            let a: EngineIdArgs = parse_args(&raw)?;
            ser(crate::config::set_current_provider(
                app.state(),
                a.engine,
                a.id,
            ))
        }
        Action::ProviderFilePaths => {
            let a: EngineArgs = parse_args(&raw)?;
            ser(Ok::<_, String>(crate::provider_files::provider_file_paths(
                a.engine,
            )))
        }
        Action::OfficialConfigRead => {
            let a: EngineArgs = parse_args(&raw)?;
            ser(crate::provider_files::official_config_read(a.engine))
        }
        Action::OfficialConfigWrite => {
            let a: OfficialConfigWriteArgs = parse_args(&raw)?;
            ser(crate::provider_files::official_config_write(
                app.state(),
                a.engine,
                a.files,
            ))
        }
        Action::ReorderProviders => {
            let a: ReorderProvidersArgs = parse_args(&raw)?;
            ser(crate::config::reorder_providers(
                app.state(),
                a.engine,
                a.ids,
            ))
        }
        Action::SetEngineEnabled => {
            let a: SetEngineEnabledArgs = parse_args(&raw)?;
            ser(crate::config::set_engine_enabled(
                app.state(),
                a.engine,
                a.enabled,
            ))
        }
    }
}
