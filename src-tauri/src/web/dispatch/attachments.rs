use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavePastedImageArgs {
    data_base64: String,
    extension: String,
}

#[derive(Deserialize)]
struct SavePastedTextArgs {
    text: String,
}

routes! {
    Attachments() async;

    save_pasted_text(a: SavePastedTextArgs) =>
        ser(crate::engine::pasted_text::save_pasted_text(a.text).await),

    save_pasted_image(a: SavePastedImageArgs) =>
        ser(crate::engine::images::save_pasted_image(a.data_base64, a.extension)),
    import_attachments(a: PathsArgs) => ser(crate::engine::images::import_attachments(a.paths)),
    // The web bridge has no OS pasteboard to read (and browsers expose no
    // file path to page JavaScript): pasted files stay limited to the
    // flavors the paste event itself carried.
    clipboard_file_snapshot =>
        ser(Ok::<crate::clipboard::ClipboardFileSnapshot, String>(
            crate::clipboard::ClipboardFileSnapshot {
                paths: Vec::new(),
                change_count: None,
            },
        )),
    // No generation either: the tree then always pastes its own item.
    clipboard_change_count => ser(Ok::<Option<u64>, String>(None)),
    // Same reason: nothing to write. The tab keeps the in-app tree
    // clipboard, so Copy/Paste inside the tree still works.
    clipboard_set_file_paths => ser(Ok::<(), String>(())),
    // The clipboard is the client machine's, not the host's: a LAN
    // browser tab has no file paths to hand over, so paste reports an
    // empty file list and the tree falls back to its own clipboard.
    paste_clipboard_items =>
        ser(Ok::<crate::files::PasteClipboardResult, String>(
            crate::files::PasteClipboardResult {
                created: Vec::new(),
                failed: Vec::new(),
            },
        )),
}
