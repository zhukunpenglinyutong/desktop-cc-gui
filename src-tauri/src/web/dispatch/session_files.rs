use super::Route::SessionFiles;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    ReadSessionFile,
    WriteSessionFile,
    OpenSessionFileInDefaultEditor,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("read_session_file", SessionFiles(Action::ReadSessionFile)),
    ("write_session_file", SessionFiles(Action::WriteSessionFile)),
    (
        "open_session_file_in_default_editor",
        SessionFiles(Action::OpenSessionFileInDefaultEditor),
    ),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        Action::ReadSessionFile => {
            let a: SessionFileArgs = parse_args(&raw)?;
            ser(crate::history::edit::read_session_file(
                app.state(),
                a.engine,
                a.session_id,
                a.workspace_path,
                a.remote_path,
            )
            .await)
        }
        Action::WriteSessionFile => {
            let a: WriteSessionFileArgs = parse_args(&raw)?;
            ser(crate::history::edit::write_session_file(
                app.state(),
                a.engine,
                a.session_id,
                a.content,
                a.expected_version,
                a.workspace_path,
                a.remote_path,
            )
            .await)
        }
        Action::OpenSessionFileInDefaultEditor => {
            let a: EngineSessionArgs = parse_args(&raw)?;
            ser(crate::history::edit::open_session_file_in_default_editor(
                app.state(),
                a.engine,
                a.session_id,
            )
            .await)
        }
    }
}
