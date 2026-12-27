use super::Route::Workspaces;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    AddWorkspace,
    PluginAddWorkspace,
    ListWorkspaces,
    ReorderWorkspaces,
    SetWorkspacePinned,
    RemoveWorkspace,
    SetWorkspaceGroup,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("add_workspace", Workspaces(Action::AddWorkspace)),
    (
        "plugin_add_workspace",
        Workspaces(Action::PluginAddWorkspace),
    ),
    ("list_workspaces", Workspaces(Action::ListWorkspaces)),
    ("reorder_workspaces", Workspaces(Action::ReorderWorkspaces)),
    (
        "set_workspace_pinned",
        Workspaces(Action::SetWorkspacePinned),
    ),
    ("remove_workspace", Workspaces(Action::RemoveWorkspace)),
    ("set_workspace_group", Workspaces(Action::SetWorkspaceGroup)),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        Action::AddWorkspace => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::history::reader::add_workspace(
                app.state(),
                a.path,
                a.meta,
                a.kind,
                a.parent_id,
            )
            .await)
        }
        Action::PluginAddWorkspace => {
            let a: PluginAddWorkspaceArgs = parse_args(&raw)?;
            ser(
                crate::plugin_caps::plugin_add_workspace(app.state(), a.plugin_id, a.path, a.meta)
                    .await,
            )
        }
        Action::ListWorkspaces => ser(crate::history::reader::list_workspaces(app.state()).await),
        Action::ReorderWorkspaces => {
            let a: IdsArgs = parse_args(&raw)?;
            ser(crate::history::reader::reorder_workspaces(app.state(), a.ids).await)
        }
        Action::SetWorkspacePinned => {
            let a: SetWorkspacePinnedArgs = parse_args(&raw)?;
            ser(crate::history::reader::set_workspace_pinned(app.state(), a.id, a.pinned).await)
        }
        Action::RemoveWorkspace => {
            let a: IdArgs = parse_args(&raw)?;
            ser(crate::history::reader::remove_workspace(app.state(), a.id).await)
        }
        Action::SetWorkspaceGroup => {
            let a: SetWorkspaceGroupArgs = parse_args(&raw)?;
            ser(crate::history::reader::set_workspace_group(app.state(), a.id, a.group_id).await)
        }
    }
}
