use super::{ImageMode, LineRow, Value};
use base64::Engine as _;
use std::path::PathBuf;

/// Image presence affects whether an otherwise empty message is visible.
/// Only the reader needs its bytes, so keep that work behind a lazy callback.
#[derive(Default)]
pub(super) struct RowImages {
    urls: Vec<String>,
    omitted: bool,
    count: u32,
}

impl RowImages {
    pub(super) fn record(&mut self, mode: ImageMode, load: impl FnOnce() -> Option<String>) {
        match mode {
            ImageMode::CountOnly => self.count += 1,
            ImageMode::SkipDataUrls => self.omitted = true,
            ImageMode::Collect => self.urls.extend(load()),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.count == 0 && !self.omitted && self.urls.is_empty()
    }

    pub(super) fn into_row(self, role: &str, text: String, ts: Option<String>) -> LineRow {
        LineRow {
            images: self.urls,
            images_omitted: self.omitted || self.count > 0,
            image_count: (self.count > 0).then_some(self.count),
            ..LineRow::new(role, text, ts)
        }
    }
}

/// Paths embedded by `kimi_prompt_with_images`, `minimax_prompt_with_images`,
/// or `agy_prompt_with_images` after the marker block, one `<image path="...">`
/// tag per attachment.
fn embedded_image_paths(block: &str) -> Vec<String> {
    const TAG: &str = "<image path=\"";
    let mut out = Vec::new();
    let mut rest = block;
    while let Some(start) = rest.find(TAG) {
        rest = &rest[start + TAG.len()..];
        match rest.find('"') {
            Some(end) => {
                out.push(rest[..end].to_string());
                rest = &rest[end..];
            }
            None => break,
        }
    }
    out
}

/// The host appends one trailer. Earlier markers and tags can be literal
/// examples in the user's question. Some writers trim image-only prompts.
pub(in crate::history) fn split_image_trailer<'a>(
    text: &'a str,
    marker: &str,
) -> (&'a str, Vec<String>) {
    let Some((before, after)) = text.rsplit_once(marker.trim()) else {
        return (text, Vec::new());
    };
    if !(before.trim().is_empty() || before.ends_with("\n\n") || before.ends_with("\r\n\r\n"))
        || !(after.starts_with('\n') || after.starts_with("\r\n"))
        || !after.trim_end().ends_with("</image>")
    {
        return (text, Vec::new());
    }
    let paths = embedded_image_paths(after);
    if paths.is_empty() {
        (text, paths)
    } else {
        (before.trim_end(), paths)
    }
}

/// pi/omp image content part (`{type:"image", data, mimeType}`) -> data URL.
///
/// pi stores inline base64, but omp (its fork) writes a content-addressed
/// reference instead — `blob:sha256:<hex>`, the shape every image this app
/// sends over its rpc prompt lands in — and keeps the bytes in the CLI's own
/// blob store. Resolving those is what lets a reopened session render the
/// picture it sent; without it the reference became a `data:` URL with the
/// reference as payload, i.e. a broken image.
pub(super) fn pi_image_part(part: &Value, engine: &str, data: &str) -> Option<String> {
    let mime = part
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or("image/png");
    match data.strip_prefix(PI_BLOB_PREFIX) {
        Some(hash) => Some(format!(
            "data:{mime};base64,{}",
            pi_blob_base64(engine, hash, mime)?
        )),
        None => Some(format!("data:{mime};base64,{data}")),
    }
}

/// Content-addressed image references in omp transcripts.
const PI_BLOB_PREFIX: &str = "blob:sha256:";

/// Cap for inlining a resolved blob into a history page. The composer refuses
/// attachments above this same 8 MiB, so every image a send can carry still
/// resolves; an oversized blob yields no image instead of megabytes of base64
/// in the page payload and the parse cache.
const MAX_BLOB_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

/// The CLI's blob file for one reference: `<agent dir>/blobs/<hex>`, with the
/// extension-suffixed sibling some writers keep as a fallback. `None` when the
/// id is not a bare 64-char lowercase hex digest (any option suffix must never
/// reach the filesystem) or no file exists.
fn pi_blob_path(engine: &str, hash: &str, mime: &str) -> Option<PathBuf> {
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let dir = crate::engine::pi_family_auth::agent_dir(engine)
        .ok()?
        .join("blobs");
    let exact = dir.join(hash);
    if exact.is_file() {
        return Some(exact);
    }
    let ext = match mime {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    };
    let with_ext = dir.join(format!("{hash}.{ext}"));
    with_ext.is_file().then_some(with_ext)
}

/// Base64 payload of one referenced blob, or `None` when it is unreadable or
/// above the inline cap — the message keeps its text, and a reference that
/// cannot be resolved locally (e.g. a remote session's transcript) degrades to
/// a missing image rather than a broken one.
fn pi_blob_base64(engine: &str, hash: &str, mime: &str) -> Option<String> {
    let path = pi_blob_path(engine, hash, mime)?;
    if std::fs::metadata(&path).ok()?.len() > MAX_BLOB_IMAGE_BYTES {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(bytes))
}

pub(super) fn image_field<'a>(part: &'a Value, key: &str) -> Option<&'a str> {
    part.get(key)?.as_str().filter(|value| !value.is_empty())
}

/// Kimi and MiniMax append a private image-path block after the actual prompt.
pub(super) fn marked_prompt(mut text: String, marker: &str, ts: Option<String>) -> super::LineRows {
    let (visible, images) = split_image_trailer(&text, marker);
    text.truncate(visible.len());
    if super::user_row_is_visible(&text, !images.is_empty()) {
        vec![LineRow {
            images,
            ..LineRow::new("user", text, ts)
        }]
    } else {
        Vec::new()
    }
}
