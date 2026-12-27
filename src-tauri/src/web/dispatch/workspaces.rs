use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginAddWorkspaceArgs {
    plugin_id: String,
    path: String,
    meta: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdsArgs {
    ids: Vec<String>,
}

#[derive(Deserialize)]
struct SetWorkspacePinnedArgs {
    id: String,
    pinned: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetWorkspaceGroupArgs {
    id: String,
    group_id: Option<String>,
}

routes! {
    Workspaces(app) async;

    add_workspace(a: PathArgs) =>
        ser(
            crate::history::reader::add_workspace(app.state(), a.path, a.meta, a.kind, a.parent_id)
                .await,
        ),
    plugin_add_workspace(a: PluginAddWorkspaceArgs) =>
        ser(
            crate::plugin_caps::plugin_add_workspace(app.state(), a.plugin_id, a.path, a.meta)
                .await,
        ),
    list_workspaces => ser(crate::history::reader::list_workspaces(app.state()).await),
    reorder_workspaces(a: IdsArgs) =>
        ser(crate::history::reader::reorder_workspaces(app.state(), a.ids).await),
    set_workspace_pinned(a: SetWorkspacePinnedArgs) =>
        ser(crate::history::reader::set_workspace_pinned(app.state(), a.id, a.pinned).await),
    remove_workspace(a: IdArgs) =>
        ser(crate::history::reader::remove_workspace(app.state(), a.id).await),
    set_workspace_group(a: SetWorkspaceGroupArgs) =>
        ser(crate::history::reader::set_workspace_group(app.state(), a.id, a.group_id).await),
}
