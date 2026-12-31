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
struct HostArgs {
    id: Option<String>,
    auth_engine: Option<String>,
    instance_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalOpenArgs {
    id: String,
    cwd: String,
    purpose: Option<crate::terminal::TerminalPurpose>,
    cols: u16,
    rows: u16,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalWriteArgs {
    id: String,
    data: String,
    instance_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalResizeArgs {
    id: String,
    cols: u16,
    rows: u16,
}

routes! {
    Terminal(app) async;

    // open-app
    open_workspace_in(a: OpenWorkspaceArgs) =>
        ser(crate::open_app::open_workspace_in(a.path, a.app, a.args).await),
    open_custom_program(a: OpenCustomProgramArgs) =>
        ser(crate::open_app::open_custom_program(a.executable_path, a.path).await),
    get_program_icon(a: GetProgramIconArgs) =>
        ser(crate::open_app::get_program_icon(a.executable_path).await),
    reveal_in_file_manager(a: PathArgs) =>
        ser(crate::open_app::reveal_in_file_manager(a.path).await),
    // terminal
    terminal_host_info(a: HostArgs) =>
        ser(crate::terminal::terminal_host_info(a.id, a.auth_engine, a.instance_id, app.state()).await),
    terminal_open(a: TerminalOpenArgs) =>
        ser(crate::terminal::terminal_open(a.id, a.cwd, a.cols, a.rows, a.purpose, app.state()).await),
    terminal_write(a: TerminalWriteArgs) =>
        ser(crate::terminal::terminal_write(a.id, a.data, a.instance_id, app.state()).await),
    terminal_resize(a: TerminalResizeArgs) =>
        ser(crate::terminal::terminal_resize(a.id, a.cols, a.rows, app.state()).await),
    terminal_close(a: IdArgs) => ser(crate::terminal::terminal_close(a.id, app.state()).await),
}
