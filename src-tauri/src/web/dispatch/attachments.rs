use super::Route::Attachments;
use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavePastedImageArgs {
    data_base64: String,
    extension: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    SavePastedImage,
    ImportAttachments,
    ClipboardFileSnapshot,
    ClipboardChangeCount,
    ClipboardSetFilePaths,
    PasteClipboardItems,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("save_pasted_image", Attachments(Action::SavePastedImage)),
    ("import_attachments", Attachments(Action::ImportAttachments)),
    (
        "clipboard_file_snapshot",
        Attachments(Action::ClipboardFileSnapshot),
    ),
    (
        "clipboard_change_count",
        Attachments(Action::ClipboardChangeCount),
    ),
    (
        "clipboard_set_file_paths",
        Attachments(Action::ClipboardSetFilePaths),
    ),
    (
        "paste_clipboard_items",
        Attachments(Action::PasteClipboardItems),
    ),
];

pub(super) fn invoke(action: Action, raw: Value) -> Result<Value, String> {
    match action {
        Action::SavePastedImage => {
            let a: SavePastedImageArgs = parse_args(&raw)?;
            ser(crate::engine::images::save_pasted_image(
                a.data_base64,
                a.extension,
            ))
        }
        Action::ImportAttachments => {
            let a: PathsArgs = parse_args(&raw)?;
            ser(crate::engine::images::import_attachments(a.paths))
        }
        // The web bridge has no OS pasteboard to read (and browsers expose no
        // file path to page JavaScript): pasted files stay limited to the
        // flavors the paste event itself carried.
        Action::ClipboardFileSnapshot => {
            ser(Ok::<crate::clipboard::ClipboardFileSnapshot, String>(
                crate::clipboard::ClipboardFileSnapshot {
                    paths: Vec::new(),
                    change_count: None,
                },
            ))
        }
        // No generation either: the tree then always pastes its own item.
        Action::ClipboardChangeCount => ser(Ok::<Option<u64>, String>(None)),
        // Same reason: nothing to write. The tab keeps the in-app tree
        // clipboard, so Copy/Paste inside the tree still works.
        Action::ClipboardSetFilePaths => ser(Ok::<(), String>(())),
        // The clipboard is the client machine's, not the host's: a LAN
        // browser tab has no file paths to hand over, so paste reports an
        // empty file list and the tree falls back to its own clipboard.
        Action::PasteClipboardItems => ser(Ok::<crate::files::PasteClipboardResult, String>(
            crate::files::PasteClipboardResult {
                created: Vec::new(),
                failed: Vec::new(),
            },
        )),
    }
}
