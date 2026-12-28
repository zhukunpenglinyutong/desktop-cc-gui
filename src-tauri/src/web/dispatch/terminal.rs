use super::Route::Terminal;
use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenWorkspaceArgs {
    path: String,
    app: Option<String>,
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenCustomProgramArgs {
    executable_path: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetProgramIconArgs {
    executable_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalOpenArgs {
    id: String,
    cwd: String,
    cols: u16,
    rows: u16,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalWriteArgs {
    id: String,
    data: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalResizeArgs {
    id: String,
    cols: u16,
    rows: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    OpenWorkspaceIn,
    OpenCustomProgram,
    GetProgramIcon,
    RevealInFileManager,
    HostInfo,
    Open,
    Write,
    Resize,
    Close,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("open_workspace_in", Terminal(Action::OpenWorkspaceIn)),
    ("open_custom_program", Terminal(Action::OpenCustomProgram)),
    ("get_program_icon", Terminal(Action::GetProgramIcon)),
    (
        "reveal_in_file_manager",
        Terminal(Action::RevealInFileManager),
    ),
    ("terminal_host_info", Terminal(Action::HostInfo)),
    ("terminal_open", Terminal(Action::Open)),
    ("terminal_write", Terminal(Action::Write)),
    ("terminal_resize", Terminal(Action::Resize)),
    ("terminal_close", Terminal(Action::Close)),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        // open-app
        Action::OpenWorkspaceIn => {
            let a: OpenWorkspaceArgs = parse_args(&raw)?;
            ser(crate::open_app::open_workspace_in(a.path, a.app, a.args).await)
        }
        Action::OpenCustomProgram => {
            let a: OpenCustomProgramArgs = parse_args(&raw)?;
            ser(crate::open_app::open_custom_program(a.executable_path, a.path).await)
        }
        Action::GetProgramIcon => {
            let a: GetProgramIconArgs = parse_args(&raw)?;
            ser(crate::open_app::get_program_icon(a.executable_path).await)
        }
        Action::RevealInFileManager => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::open_app::reveal_in_file_manager(a.path).await)
        }
        // terminal
        Action::HostInfo => ser(Ok(crate::terminal::terminal_host_info())),
        Action::Open => {
            let a: TerminalOpenArgs = parse_args(&raw)?;
            ser(crate::terminal::terminal_open(a.id, a.cwd, a.cols, a.rows, app.state()).await)
        }
        Action::Write => {
            let a: TerminalWriteArgs = parse_args(&raw)?;
            ser(crate::terminal::terminal_write(a.id, a.data, app.state()).await)
        }
        Action::Resize => {
            let a: TerminalResizeArgs = parse_args(&raw)?;
            ser(crate::terminal::terminal_resize(a.id, a.cols, a.rows, app.state()).await)
        }
        Action::Close => {
            let a: IdArgs = parse_args(&raw)?;
            ser(crate::terminal::terminal_close(a.id, app.state()).await)
        }
    }
}
