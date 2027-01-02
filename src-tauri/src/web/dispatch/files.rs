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
struct SymbolArgs {
    path: String,
    query: crate::files::SymbolQuery,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchMessagesArgs {
    query: String,
    limit: Option<u32>,
    offset: Option<u32>,
}

routes! {
    Files(app) async;

    // files
    list_dir(a: ListDirArgs) =>
        ser(crate::files::list_dir(app.state(), a.path, a.git_ignore_root).await),
    read_file(a: PathArgs) => ser(crate::files::read_file(app.state(), a.path, a.encoding).await),
    write_file(a: WriteFileArgs) =>
        ser(crate::files::write_file(
            app.state(),
            a.path,
            a.content,
            a.encoding,
            a.bom,
            a.line_ending,
        )
        .await),
    create_dir(a: PathArgs) => ser(crate::files::create_dir(app.state(), a.path).await),
    create_file(a: PathArgs) => ser(crate::files::create_file(app.state(), a.path).await),
    rename_item(a: RenameItemArgs) =>
        ser(crate::files::rename_item(app.state(), a.from, a.to).await),
    trash_item(a: PathArgs) => ser(crate::files::trash_item(app.state(), a.path).await),
    duplicate_item(a: PathArgs) => ser(crate::files::duplicate_item(app.state(), a.path).await),
    paste_item(a: PasteItemArgs) =>
        ser(crate::files::paste_item(app.state(), a.source, a.target_dir).await),
    search_text(a: SearchTextArgs) =>
        ser(crate::files::search_text(app.state(), a.path, a.query).await),
    find_symbol_sources(a: SymbolArgs) =>
        ser(crate::files::find_symbol_sources(app.state(), a.path, a.query).await),
    search_messages(a: SearchMessagesArgs) =>
        ser(crate::history::search::search_messages(app.state(), a.query, a.limit, a.offset).await),
    list_file_index(a: FileIndexArgs) =>
        ser(crate::files::list_file_index(app.state(), a.path, a.include_ignored).await),
    list_slash_commands(a: PathArgs) =>
        ser(crate::slash_commands::list_slash_commands(app.state(), a.path).await),
}
