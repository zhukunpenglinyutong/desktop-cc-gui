use super::Route::Plugins;
use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginReadFileArgs {
    id: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginReadArtworkArgs {
    id: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginIdArgs {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginStorageKeyArgs {
    id: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginStorageSetArgs {
    id: String,
    key: String,
    value: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginAssetIdArgs {
    plugin_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginAssetPathArgs {
    plugin_id: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginAssetRevokeArgs {
    plugin_id: String,
    grant_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    List,
    ReadArtwork,
    ReadFile,
    StorageGet,
    StorageSet,
    StorageDelete,
    AssetGrantDirectory,
    AssetGrantFile,
    AssetListDirectories,
    AssetRevokeDirectory,
    RevealPath,
    FetchIndex,
    FetchFeatured,
    FetchMarketReadme,
    CheckUpdates,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("plugin_list", Plugins(Action::List)),
    ("plugin_read_artwork", Plugins(Action::ReadArtwork)),
    ("plugin_read_file", Plugins(Action::ReadFile)),
    ("plugin_storage_get", Plugins(Action::StorageGet)),
    ("plugin_storage_set", Plugins(Action::StorageSet)),
    ("plugin_storage_delete", Plugins(Action::StorageDelete)),
    (
        "plugin_asset_grant_directory",
        Plugins(Action::AssetGrantDirectory),
    ),
    ("plugin_asset_grant_file", Plugins(Action::AssetGrantFile)),
    (
        "plugin_asset_list_directories",
        Plugins(Action::AssetListDirectories),
    ),
    (
        "plugin_asset_revoke_directory",
        Plugins(Action::AssetRevokeDirectory),
    ),
    ("plugin_reveal_path", Plugins(Action::RevealPath)),
    ("plugin_fetch_index", Plugins(Action::FetchIndex)),
    ("plugin_fetch_featured", Plugins(Action::FetchFeatured)),
    (
        "plugin_fetch_market_readme",
        Plugins(Action::FetchMarketReadme),
    ),
    ("plugin_check_updates", Plugins(Action::CheckUpdates)),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        // plugins (plan §9 risk table ruling): read commands ride the bridge
        // so web clients render plugin UI; install/uninstall/enable stay
        // desktop-only. Storage writes ride it too: the same authenticated
        // device already reads plugin state, and plugins call `storage.set`
        // fire-and-forget, so falling through to unknown turned a routine
        // save into an unhandled rejection (the web crash report). Writes go
        // through the desktop command's own enabled/quarantined guard.
        Action::List => ser(crate::plugins::plugin_list(app.state()).await),
        Action::ReadArtwork => {
            let a: PluginReadArtworkArgs = parse_args(&raw)?;
            ser(crate::plugins::plugin_read_artwork(a.id, a.path))
        }
        Action::ReadFile => {
            let a: PluginReadFileArgs = parse_args(&raw)?;
            ser(crate::plugins::plugin_read_file(a.id, a.name))
        }
        Action::StorageGet => {
            let a: PluginStorageKeyArgs = parse_args(&raw)?;
            ser(crate::plugins::plugin_storage_get(app.state(), a.id, a.key))
        }
        Action::StorageSet => {
            let a: PluginStorageSetArgs = parse_args(&raw)?;
            ser(crate::plugins::plugin_storage_set(app.state(), a.id, a.key, a.value).await)
        }
        Action::StorageDelete => {
            let a: PluginStorageKeyArgs = parse_args(&raw)?;
            ser(crate::plugins::plugin_storage_delete(app.state(), a.id, a.key).await)
        }
        // Asset capabilities use the same authenticated bridge and the same
        // backend permission gates as desktop; they grant no general file
        // access, so unlike document-storage writes they are routed here.
        Action::AssetGrantDirectory => {
            let a: PluginAssetPathArgs = parse_args(&raw)?;
            ser(crate::plugins::assets::plugin_asset_grant_directory(a.plugin_id, a.path).await)
        }
        Action::AssetGrantFile => {
            let a: PluginAssetPathArgs = parse_args(&raw)?;
            ser(crate::plugins::assets::plugin_asset_grant_file(a.plugin_id, a.path).await)
        }
        Action::AssetListDirectories => {
            let a: PluginAssetIdArgs = parse_args(&raw)?;
            ser(crate::plugins::assets::plugin_asset_list_directories(
                a.plugin_id,
            ))
        }
        Action::AssetRevokeDirectory => {
            let a: PluginAssetRevokeArgs = parse_args(&raw)?;
            ser(crate::plugins::assets::plugin_asset_revoke_directory(
                a.plugin_id,
                a.grant_id,
            ))
        }
        Action::RevealPath => {
            let a: PluginAssetPathArgs = parse_args(&raw)?;
            ser(crate::plugins::assets::plugin_reveal_path(a.plugin_id, a.path).await)
        }
        // Marketplace browsing is read-only too, so the web client renders
        // the market page; plugin_install_from_marketplace stays desktop-only.
        Action::FetchIndex => ser(crate::plugins::market::plugin_fetch_index(false).await),
        Action::FetchFeatured => ser(crate::plugins::market::plugin_fetch_featured(false).await),
        Action::FetchMarketReadme => {
            let a: PluginIdArgs = parse_args(&raw)?;
            ser(crate::plugins::market::plugin_fetch_market_readme(a.id).await)
        }
        Action::CheckUpdates => ser(crate::plugins::market::plugin_check_updates().await),
    }
}
