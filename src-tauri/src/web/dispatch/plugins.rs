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

routes! {
    Plugins(app) async;

    // plugins (plan §9 risk table ruling): read commands ride the bridge
    // so web clients render plugin UI; install/uninstall/enable stay
    // desktop-only. Storage writes ride it too: the same authenticated
    // device already reads plugin state, and plugins call `storage.set`
    // fire-and-forget, so falling through to unknown turned a routine
    // save into an unhandled rejection (the web crash report). Writes go
    // through the desktop command's own enabled/quarantined guard.
    plugin_list => ser(crate::plugins::plugin_list(app.state()).await),
    plugin_read_artwork(a: PluginReadArtworkArgs) =>
        ser(crate::plugins::plugin_read_artwork(a.id, a.path)),
    plugin_read_file(a: PluginReadFileArgs) => ser(crate::plugins::plugin_read_file(a.id, a.name)),
    plugin_storage_get(a: PluginStorageKeyArgs) =>
        ser(crate::plugins::plugin_storage_get(app.state(), a.id, a.key)),
    plugin_storage_set(a: PluginStorageSetArgs) =>
        ser(crate::plugins::plugin_storage_set(app.state(), a.id, a.key, a.value).await),
    plugin_storage_delete(a: PluginStorageKeyArgs) =>
        ser(crate::plugins::plugin_storage_delete(app.state(), a.id, a.key).await),
    // Asset capabilities use the same authenticated bridge and the same
    // backend permission gates as desktop; they grant no general file
    // access, so unlike document-storage writes they are routed here.
    plugin_asset_grant_directory(a: PluginAssetPathArgs) =>
        ser(crate::plugins::assets::plugin_asset_grant_directory(a.plugin_id, a.path).await),
    plugin_asset_grant_file(a: PluginAssetPathArgs) =>
        ser(crate::plugins::assets::plugin_asset_grant_file(a.plugin_id, a.path).await),
    plugin_asset_list_directories(a: PluginAssetIdArgs) =>
        ser(crate::plugins::assets::plugin_asset_list_directories(a.plugin_id)),
    plugin_asset_revoke_directory(a: PluginAssetRevokeArgs) =>
        ser(crate::plugins::assets::plugin_asset_revoke_directory(a.plugin_id, a.grant_id)),
    plugin_reveal_path(a: PluginAssetPathArgs) =>
        ser(crate::plugins::assets::plugin_reveal_path(a.plugin_id, a.path).await),
    // Marketplace browsing is read-only too, so the web client renders
    // the market page; plugin_install_from_marketplace stays desktop-only.
    plugin_fetch_index => ser(crate::plugins::market::plugin_fetch_index(false).await),
    plugin_fetch_featured => ser(crate::plugins::market::plugin_fetch_featured(false).await),
    plugin_fetch_market_readme(a: PluginIdArgs) =>
        ser(crate::plugins::market::plugin_fetch_market_readme(a.id).await),
    plugin_check_updates => ser(crate::plugins::market::plugin_check_updates().await),
}
