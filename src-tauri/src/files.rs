//! Tauri file commands and their wire types. Blocking work is delegated to
//! modules that share the same authorization checks for all callers.
mod access;
mod copy;
mod encoding;
mod index;
mod symbols;

use serde::Serialize;
use std::path::Path;
use std::sync::Arc;

#[cfg(test)]
pub(crate) use access::request_path_probes;
pub(crate) use access::{
    canonicalize_lenient, ensure_allowed, image_response_headers, read_scoped_image,
};
pub(crate) use copy::rename_exclusive;
pub(crate) use encoding::{image_mime, is_image};
pub use symbols::{SymbolQuery, SymbolSources};

use access::grant_dir_for;
use copy::{copy_clipboard_items_into, copy_item_into_dir};
use encoding::{encode_text, read_file_blocking};
use index::{list_dir_blocking, list_file_index_blocking, search_text_blocking};

const MAX_READ_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime_ms: i64,
    /// Git ignores this entry (`.gitignore` / info/exclude / global excludes,
    /// and `.git` itself); see `git_ignore.rs`. Omitted when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ignored: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileContent {
    pub kind: String, // "text" | "image" | "binary"
    pub text: Option<String>,
    pub data_url: Option<String>,
    pub truncated: bool,
    pub encoding: Option<String>,
    pub bom: bool,
    pub decode_error: bool,
    pub line_ending: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub path: String,
    pub line: usize,
    pub text: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileIndexEntry {
    /// Workspace-relative path, "/" separators (the frontend re-joins it
    /// with the root — absolute paths would double the IPC payload).
    pub rel: String,
    pub is_dir: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileOpResult {
    pub path: String,
    pub is_dir: bool,
}

/// Outcome of pasting the OS clipboard: items that landed, and the reason
/// each rejected one stayed behind (one bad entry must not lose the rest).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PasteClipboardResult {
    pub created: Vec<FileOpResult>,
    pub failed: Vec<String>,
}

/// Resolve the directory a `grant_root` call would cover — the confirm
/// dialog shows this so the user sees the real scope before approving.
/// Pure: no mutation.
#[tauri::command]
pub fn grant_scope(path: String) -> Result<String, String> {
    Ok(grant_dir_for(&path)?.to_string_lossy().to_string())
}

/// Persist a user-approved directory as an allowed root for every file
/// command. Desktop-only by design: the web-access bridge must not widen
/// the filesystem boundary from a remote client, so web.rs has no route
/// for this command.
#[tauri::command]
pub async fn grant_root(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    path: String,
) -> Result<(), String> {
    let db = Arc::clone(&db);
    tauri::async_runtime::spawn_blocking(move || grant_root_in(&db, &path))
        .await
        .map_err(|e| e.to_string())?
}

fn grant_root_in(db: &crate::db::Db, path: &str) -> Result<(), String> {
    let dir = grant_dir_for(path)?;
    // A grant for a file the agent has yet to write can name a directory
    // that does not exist. Engines skip missing extra roots and the agent
    // cannot create one outside its allowed dirs, so create it here or the
    // approved grant never takes effect.
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    db.add_granted_root(&dir.to_string_lossy())
}

#[tauri::command]
pub fn list_granted_roots(db: tauri::State<'_, Arc<crate::db::Db>>) -> Result<Vec<String>, String> {
    db.granted_roots()
}

#[tauri::command]
pub async fn revoke_granted_root(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    path: String,
) -> Result<(), String> {
    let db = Arc::clone(&db);
    tauri::async_runtime::spawn_blocking(move || db.remove_granted_root(path.trim()))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn list_dir(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    path: String,
    git_ignore_root: Option<String>,
) -> Result<Vec<DirEntry>, String> {
    let db = Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || {
        list_dir_blocking(&db, &path, git_ignore_root.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn read_file(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    path: String,
    encoding: Option<String>,
) -> Result<FileContent, String> {
    let db = Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || {
        read_file_blocking(&db, &path, encoding.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn write_file(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    path: String,
    content: String,
    encoding: Option<String>,
    bom: Option<bool>,
    line_ending: Option<String>,
) -> Result<(), String> {
    let db = Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || {
        write_file_in(
            &db,
            &path,
            &content,
            encoding.as_deref(),
            bom.unwrap_or(false),
            line_ending.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

fn write_file_in(
    db: &crate::db::Db,
    path: &str,
    content: &str,
    encoding: Option<&str>,
    bom: bool,
    line_ending: Option<&str>,
) -> Result<(), String> {
    let file = ensure_allowed(path, db)?;
    let bytes = encode_text(content, encoding.unwrap_or("utf-8"), bom, line_ending)?;
    std::fs::write(&file, bytes).map_err(|e| format!("write {}: {e}", file.display()))?;
    crate::git::invalidate_workspace_vcs_metadata(file.parent().unwrap_or(&file));
    Ok(())
}

/// Desktop-only Markdown export: opens the native save dialog and writes
/// directly to the user-selected destination so exports can target Desktop,
/// Downloads, or any other folder without widening `write_file`'s workspace
/// allowlist. Intentionally omitted from `web/dispatch.rs`.
#[tauri::command]
pub async fn save_markdown_export(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    title: String,
    default_filename: String,
    content: String,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::{DialogExt as _, FilePath};

    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_parent(&window)
        .set_title(&title)
        .set_file_name(&default_filename)
        .add_filter("Markdown", &["md"])
        .save_file(move |picked| {
            let _ = tx.send(picked);
        });

    let picked = rx.await.map_err(|_| "save dialog closed".to_string())?;
    let Some(file_path) = picked else {
        return Ok(None);
    };
    let path = match file_path {
        FilePath::Path(path) => path,
        FilePath::Url(url) => url
            .to_file_path()
            .map_err(|_| format!("unsupported save destination: {url}"))?,
    };
    let display = path.to_string_lossy().to_string();
    tauri::async_runtime::spawn_blocking(move || write_markdown_export_file(&path, &content))
        .await
        .map_err(|e| e.to_string())??;
    Ok(Some(display))
}

pub(crate) fn write_markdown_export_file(path: &std::path::Path, content: &str) -> Result<(), String> {
    crate::settings::atomic_write_document(path, content)?;
    crate::git::invalidate_workspace_vcs_metadata(path.parent().unwrap_or(path));
    Ok(())
}

#[tauri::command]
pub async fn create_dir(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    path: String,
) -> Result<(), String> {
    let db = Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let dir = ensure_allowed(&path, &db)?;
        std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))
    })
    .await
    .map_err(|e| e.to_string())?
}
/// "New file" from the tree context menu: `create_new` fails instead of
/// clobbering when the name is taken (write_file overwrites by design).
#[tauri::command]
pub async fn create_file(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    path: String,
) -> Result<(), String> {
    let db = Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let file = ensure_allowed(&path, &db)?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&file)
            .map(|_| ())
            .map_err(|e| format!("create {}: {e}", file.display()))?;
        crate::git::invalidate_workspace_vcs_metadata(file.parent().unwrap_or(&file));
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn rename_item(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    from: String,
    to: String,
) -> Result<(), String> {
    let db = Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || rename_item_in(&db, &from, &to))
        .await
        .map_err(|e| e.to_string())?
}

fn rename_item_in(db: &crate::db::Db, from: &str, to: &str) -> Result<(), String> {
    // A canonicalized destination can silently restore the old case or
    // resolve an existing symlink. Check both the full path and the parent,
    // then operate on the requested directory entry under that parent.
    let entry = |path: &str| {
        ensure_allowed(path, db)?;
        let requested = Path::new(path);
        let name = requested.file_name().ok_or("invalid rename path")?;
        let parent = requested
            .parent()
            .and_then(Path::to_str)
            .ok_or("invalid rename path")?;
        Ok::<_, String>(ensure_allowed(parent, db)?.join(name))
    };
    let src = entry(from)?;
    let dst = entry(to)?;
    // Never fall back to check-then-replace if a mount lacks this operation.
    copy::rename_exclusive(&src, &dst).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists
            || (e.kind() == std::io::ErrorKind::PermissionDenied && dst.symlink_metadata().is_ok())
        {
            "RENAME_TARGET_EXISTS".to_string()
        } else {
            format!("rename {} -> {}: {e}", src.display(), dst.display())
        }
    })?;
    let src_parent = src.parent().unwrap_or(&src);
    let dst_parent = dst.parent().unwrap_or(&dst);
    crate::git::invalidate_workspace_vcs_metadata(src_parent);
    if dst_parent != src_parent {
        crate::git::invalidate_workspace_vcs_metadata(dst_parent);
    }
    Ok(())
}

/// Move `path` to the OS trash in-process. On macOS the trash crate defaults
/// to asking Finder through `osascript`: an Automation permission prompt, and
/// an osascript → Finder process chain that endpoint security associates
/// with macOS stealers. NSFileManager's `trashItemAtURL` needs neither. The
/// trade-off: Finder's "Put Back" may be missing for these items; dragging
/// them out of the Trash still restores them.
pub(crate) fn move_to_trash(path: &Path) -> Result<(), trash::Error> {
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut context = trash::TrashContext::default();
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        context.set_delete_method(DeleteMethod::NsFileManager);
    }
    context.delete(path)
}

#[tauri::command]
pub async fn trash_item(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    path: String,
) -> Result<(), String> {
    let db = Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let target = ensure_allowed(&path, &db)?;
        move_to_trash(&target).map_err(|e| format!("trash {}: {e}", target.display()))?;
        crate::git::invalidate_workspace_vcs_metadata(target.parent().unwrap_or(&target));
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn duplicate_item(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    path: String,
) -> Result<FileOpResult, String> {
    let db = Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let source = ensure_allowed(&path, &db)?;
        let meta = std::fs::symlink_metadata(&source)
            .map_err(|e| format!("stat {}: {e}", source.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("cannot copy symlink {}", source.display()));
        }
        let parent = source
            .parent()
            .ok_or_else(|| format!("invalid path {}", source.display()))?;
        let destination = copy_item_into_dir(&source, meta.is_dir(), parent, false)?;
        crate::git::invalidate_workspace_vcs_metadata(parent);
        Ok(FileOpResult {
            path: destination.to_string_lossy().into_owned(),
            is_dir: meta.is_dir(),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn paste_item(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    source: String,
    target_dir: String,
) -> Result<FileOpResult, String> {
    let db = Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let source = ensure_allowed(&source, &db)?;
        let dir = ensure_allowed(&target_dir, &db)?;
        if !dir.is_dir() {
            return Err(format!("{} is not a directory", dir.display()));
        }
        let meta = std::fs::symlink_metadata(&source)
            .map_err(|e| format!("stat {}: {e}", source.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("cannot copy symlink {}", source.display()));
        }
        let destination = copy_item_into_dir(&source, meta.is_dir(), &dir, true)?;
        crate::git::invalidate_workspace_vcs_metadata(&dir);
        Ok(FileOpResult {
            path: destination.to_string_lossy().into_owned(),
            is_dir: meta.is_dir(),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Paste whatever file list the OS clipboard holds (a Finder / Explorer
/// copy). Empty `created` + empty `failed` means the clipboard carried no
/// file at all; the frontend then falls back to its own tree clipboard.
///
/// Only the clipboard read runs on the main thread. The copy, which can be a
/// whole folder from another volume, runs on a blocking worker like
/// `paste_item`, so the window keeps responding while it lasts.
#[tauri::command]
pub async fn paste_clipboard_items(
    app: tauri::AppHandle,
    db: tauri::State<'_, Arc<crate::db::Db>>,
    target_dir: String,
) -> Result<PasteClipboardResult, String> {
    let db = Arc::clone(db.inner());
    let dir = tauri::async_runtime::spawn_blocking(move || {
        let dir = ensure_allowed(&target_dir, &db)?;
        if !dir.is_dir() {
            return Err(format!("{} is not a directory", dir.display()));
        }
        Ok(dir)
    })
    .await
    .map_err(|e| e.to_string())??;
    let snapshot = crate::clipboard::os_file_snapshot_on_main_thread(&app).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let result = copy_clipboard_items_into(&snapshot.paths, &dir);
        if !result.created.is_empty() {
            crate::git::invalidate_workspace_vcs_metadata(&dir);
        }
        result
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn search_text(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    path: String,
    query: String,
) -> Result<Vec<SearchHit>, String> {
    let db = Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || search_text_blocking(&db, &path, &query))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn find_symbol_sources(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    path: String,
    query: SymbolQuery,
) -> Result<SymbolSources, String> {
    let db = Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || symbols::find_sources(&db, &path, query))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn list_file_index(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    path: String,
    include_ignored: Option<bool>,
) -> Result<Vec<FileIndexEntry>, String> {
    let db = Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || {
        list_file_index_blocking(&db, &path, include_ignored.unwrap_or(false))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests;
