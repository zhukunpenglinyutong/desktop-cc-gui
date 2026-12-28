use super::Route::Files;
use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListDirArgs {
    path: String,
    /// File tree root: opts into per-entry Git ignore flags.
    git_ignore_root: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileIndexArgs {
    path: String,
    /// Optional: include gitignored entries (chat file-link fallback).
    #[serde(default)]
    include_ignored: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteFileArgs {
    path: String,
    content: String,
    encoding: Option<String>,
    bom: Option<bool>,
    line_ending: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenameItemArgs {
    from: String,
    to: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PasteItemArgs {
    source: String,
    target_dir: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchTextArgs {
    path: String,
    query: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchMessagesArgs {
    query: String,
    limit: Option<u32>,
    offset: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    ListDir,
    ReadFile,
    WriteFile,
    CreateDir,
    CreateFile,
    RenameItem,
    TrashItem,
    DuplicateItem,
    PasteItem,
    SearchText,
    SearchMessages,
    ListFileIndex,
    ListSlashCommands,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("list_dir", Files(Action::ListDir)),
    ("read_file", Files(Action::ReadFile)),
    ("write_file", Files(Action::WriteFile)),
    ("create_dir", Files(Action::CreateDir)),
    ("create_file", Files(Action::CreateFile)),
    ("rename_item", Files(Action::RenameItem)),
    ("trash_item", Files(Action::TrashItem)),
    ("duplicate_item", Files(Action::DuplicateItem)),
    ("paste_item", Files(Action::PasteItem)),
    ("search_text", Files(Action::SearchText)),
    ("search_messages", Files(Action::SearchMessages)),
    ("list_file_index", Files(Action::ListFileIndex)),
    ("list_slash_commands", Files(Action::ListSlashCommands)),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        // files
        Action::ListDir => {
            let a: ListDirArgs = parse_args(&raw)?;
            ser(crate::files::list_dir(app.state(), a.path, a.git_ignore_root).await)
        }
        Action::ReadFile => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::files::read_file(app.state(), a.path, a.encoding).await)
        }
        Action::WriteFile => {
            let a: WriteFileArgs = parse_args(&raw)?;
            ser(crate::files::write_file(
                app.state(),
                a.path,
                a.content,
                a.encoding,
                a.bom,
                a.line_ending,
            )
            .await)
        }
        Action::CreateDir => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::files::create_dir(app.state(), a.path).await)
        }
        Action::CreateFile => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::files::create_file(app.state(), a.path).await)
        }
        Action::RenameItem => {
            let a: RenameItemArgs = parse_args(&raw)?;
            ser(crate::files::rename_item(app.state(), a.from, a.to).await)
        }
        Action::TrashItem => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::files::trash_item(app.state(), a.path).await)
        }
        Action::DuplicateItem => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::files::duplicate_item(app.state(), a.path).await)
        }
        Action::PasteItem => {
            let a: PasteItemArgs = parse_args(&raw)?;
            ser(crate::files::paste_item(app.state(), a.source, a.target_dir).await)
        }
        Action::SearchText => {
            let a: SearchTextArgs = parse_args(&raw)?;
            ser(crate::files::search_text(app.state(), a.path, a.query).await)
        }
        Action::SearchMessages => {
            let a: SearchMessagesArgs = parse_args(&raw)?;
            ser(
                crate::history::search::search_messages(app.state(), a.query, a.limit, a.offset)
                    .await,
            )
        }
        Action::ListFileIndex => {
            let a: FileIndexArgs = parse_args(&raw)?;
            ser(crate::files::list_file_index(app.state(), a.path, a.include_ignored).await)
        }
        Action::ListSlashCommands => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::slash_commands::list_slash_commands(app.state(), a.path).await)
        }
    }
}
