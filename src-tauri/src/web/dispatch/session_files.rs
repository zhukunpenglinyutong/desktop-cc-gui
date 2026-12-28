use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionFileArgs {
    pub(super) engine: String,
    pub(super) session_id: String,
    pub(super) workspace_path: Option<String>,
    pub(super) remote_path: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteSessionFileArgs {
    engine: String,
    session_id: String,
    content: String,
    expected_version: String,
    workspace_path: Option<String>,
    remote_path: Option<String>,
}

routes! {
    SessionFiles(app) async;

    read_session_file(a: SessionFileArgs) =>
        ser(crate::history::edit::read_session_file(
            app.state(),
            a.engine,
            a.session_id,
            a.workspace_path,
            a.remote_path,
        )
        .await),
    write_session_file(a: WriteSessionFileArgs) =>
        ser(crate::history::edit::write_session_file(
            app.state(),
            a.engine,
            a.session_id,
            a.content,
            a.expected_version,
            a.workspace_path,
            a.remote_path,
        )
        .await),
    open_session_file_in_default_editor(a: EngineSessionArgs) =>
        ser(crate::history::edit::open_session_file_in_default_editor(
            app.state(),
            a.engine,
            a.session_id,
        )
        .await),
}
