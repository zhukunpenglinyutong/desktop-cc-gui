use base64::Engine as _;
use serde_json::{json, Value};
use std::io::{Cursor, Read as _};
use std::path::{Path, PathBuf};
/// Pasted clipboard images arrive as bytes with no path; every engine consumes
/// real files (codex `-i`, kimi path injection, pi/omp `@file`), so persist
/// them under app home and hand back the absolute path. Mirrors the 8MB cap
/// `load_image` enforces on read.
const MAX_PASTED_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const PASTED_IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

pub(crate) fn pasted_images_dir() -> PathBuf {
    crate::paths::app_home().join("pasted-images")
}

/// Reject obviously-oversized base64 before spending CPU on the decode:
/// 8MB of binary is ~11.2MB of base64.
fn base64_fits_limit(clean_len: usize) -> bool {
    clean_len <= MAX_PASTED_IMAGE_BYTES / 3 * 4 + 8
}

/// Data URLs from transcripts are not always emitted by the same encoder:
/// browsers accept whitespace and omitted trailing padding, so accept both and
/// hand downstream consumers a canonical padded payload.
fn normalize_base64(payload: &str) -> Option<String> {
    let mut clean: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    let remainder = clean.len() % 4;
    if remainder == 1 {
        return None;
    }
    if remainder != 0 {
        clean.extend(std::iter::repeat('=').take(4 - remainder));
    }
    Some(clean)
}

/// Persist validated image bytes under pasted-images with a UUID name.
fn store_image_bytes(bytes: &[u8], ext: &str) -> Result<String, String> {
    store_image_bytes_in(&pasted_images_dir(), bytes, ext)
}

fn store_image_bytes_in(dir: &Path, bytes: &[u8], ext: &str) -> Result<String, String> {
    if bytes.is_empty() {
        return Err("empty image payload".to_string());
    }
    if bytes.len() > MAX_PASTED_IMAGE_BYTES {
        return Err("pasted image exceeds 8MB".to_string());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("create pasted image dir: {e}"))?;
    let path = dir.join(format!("paste-{}.{}", uuid::Uuid::new_v4(), ext));
    std::fs::write(&path, bytes).map_err(|e| format!("write pasted image: {e}"))?;
    Ok(path.to_string_lossy().to_string())
}

#[tauri::command]
pub fn save_pasted_image(data_base64: String, extension: String) -> Result<String, String> {
    save_pasted_image_to(&pasted_images_dir(), &data_base64, &extension)
}

fn save_pasted_image_to(dir: &Path, data_base64: &str, extension: &str) -> Result<String, String> {
    let ext = extension.trim().to_ascii_lowercase();
    if !PASTED_IMAGE_EXTENSIONS.contains(&ext.as_str()) {
        return Err(format!("unsupported image extension: {ext}"));
    }
    let clean: String = data_base64.chars().filter(|c| !c.is_whitespace()).collect();
    if !base64_fits_limit(clean.len()) {
        return Err("pasted image exceeds 8MB".to_string());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(clean.as_bytes())
        .map_err(|_| "invalid base64 payload".to_string())?;
    store_image_bytes_in(dir, &bytes, &ext)
}

/// Images the user picked via the system open dialog arrive as arbitrary
/// absolute paths; that explicit choice IS the authorization, so the source
/// needs no workspace confinement — but only a copy inside the sandbox is
/// handed back, keeping every downstream consumer confined.
#[tauri::command]
pub fn import_attachments(paths: Vec<String>) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for raw in paths {
        let path = PathBuf::from(raw.trim());
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !PASTED_IMAGE_EXTENSIONS.contains(&ext.as_str()) {
            eprintln!(
                "[images] import skipped (bad extension): {}",
                path.display()
            );
            continue;
        }
        let result = std::fs::metadata(&path)
            .map_err(|e| format!("stat {}: {e}", path.display()))
            .and_then(|meta| {
                if meta.len() > MAX_PASTED_IMAGE_BYTES as u64 {
                    return Err(format!("{} exceeds 8MB", path.display()));
                }
                std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))
            })
            .and_then(|bytes| store_image_bytes(&bytes, &ext));
        match result {
            Ok(stored) => out.push(stored),
            Err(error) => eprintln!("[images] import skipped: {error}"),
        }
    }
    Ok(out)
}

/// Queued messages hold pasted-image paths, but the queue lives in memory
/// only, so nothing references these files after a restart: sweep the dir at
/// startup to keep app home from growing without bound.
pub fn sweep_pasted_images() {
    let dir = pasted_images_dir();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    // 1x1 red PNG.
    const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    #[test]
    fn round_trips_png_to_pasted_images_dir() {
        let dir = std::env::temp_dir().join(format!("ccgui-paste-roundtrip-{}", uuid::Uuid::new_v4()));
        let path = save_pasted_image_to(&dir.join("pasted-images"), PNG_B64, "png").unwrap();
        let written = std::fs::read(&path).unwrap();
        assert_eq!(
            written,
            base64::engine::general_purpose::STANDARD
                .decode(PNG_B64)
                .unwrap()
        );
        assert!(path.contains("pasted-images"));
        assert!(path.ends_with(".png"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_unknown_extension() {
        assert!(save_pasted_image(PNG_B64.to_string(), "exe".to_string()).is_err());
    }

    #[test]
    fn outbound_images_are_deduplicated_and_reduced_before_transport() {
        let dir = std::env::temp_dir().join(format!("ccgui-image-budget-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let workspace = dir.as_path();
        let mut state = 0x7a64_319bu32;
        let original = image::RgbImage::from_fn(950, 950, |_, _| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let [r, g, b, _] = state.to_le_bytes();
            image::Rgb([r, g, b])
        });
        original.save(workspace.join("large.png")).unwrap();
        std::fs::copy(workspace.join("large.png"), workspace.join("copy.png")).unwrap();
        let original_bytes = std::fs::metadata(workspace.join("large.png")).unwrap().len();
        assert!(original_bytes > 2 * 1024 * 1024);

        let (paths, adjusted) = prepare_turn_images(
            &[
                "large.png".into(),
                "large.png".into(),
                "copy.png".into(),
                format!("data:image/png;base64,{PNG_B64}"),
            ],
            workspace,
            workspace,
        ).unwrap();
        assert_eq!(paths.len(), 2);
        assert_eq!(adjusted, 1);
        let total: u64 = paths.iter().map(|path| std::fs::metadata(path).unwrap().len()).sum();
        assert!(total <= MAX_TURN_IMAGE_BYTES as u64);
        assert!(image::open(&paths[0]).unwrap().width() > 0);
        assert_eq!(std::fs::metadata(workspace.join("large.png")).unwrap().len(), original_bytes);
        let payload = claude_stdin_message("Edited", &paths, workspace).unwrap();
        assert!(payload.len() < 513 * 1024);
        let content: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(content["message"]["content"].as_array().unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tall_screenshot_is_supported_and_only_the_rewind_copy_is_reduced() {
        let dir = std::env::temp_dir().join(format!("ccgui-tall-image-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let mut rng = 321u32;
        let image = image::RgbImage::from_fn(240, 8_300, |_, _| {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            let [r, g, b, _] = rng.to_le_bytes();
            image::Rgb([r, g, b])
        });
        let path = dir.join("tall.jpg");
        image.save(&path).unwrap();
        let original = std::fs::read(&path).unwrap();
        assert!(original.len() > MAX_TURN_IMAGE_BYTES);
        assert!(original.len() < MAX_PASTED_IMAGE_BYTES);

        let (_, base64) = load_image("tall.jpg", &dir).unwrap();
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(base64).unwrap(), original);
        let (staged, adjusted) = prepare_turn_images(&["tall.jpg".into()], &dir, &dir).unwrap();
        assert_eq!(adjusted, 1);
        assert!(std::fs::metadata(&staged[0]).unwrap().len() <= MAX_TURN_IMAGE_BYTES as u64);
        assert_eq!(image::open(path).unwrap().height(), 8_300);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_garbage_base64_and_empty_payload() {
        assert!(save_pasted_image("!!!not-base64!!!".to_string(), "png".to_string()).is_err());
        assert!(save_pasted_image(String::new(), "png".to_string()).is_err());
    }

    #[test]
    fn history_image_reference_is_resolved_for_resend() {
        let reference =
            crate::history::images::externalize(&format!("data:image/png;base64,{PNG_B64}"))
                .unwrap();
        assert!(crate::history::images::is_ref(&reference));

        let (mime, payload) = load_image(&reference, Path::new("/workspace")).unwrap();

        assert_eq!(mime, "image/png");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(payload)
                .unwrap(),
            base64::engine::general_purpose::STANDARD
                .decode(PNG_B64)
                .unwrap()
        );
        let path = absolutize_image_path(&reference, Path::new("/workspace"))
            .expect("path-based engines must receive the stored original");
        assert_eq!(
            std::fs::read(path).unwrap(),
            base64::engine::general_purpose::STANDARD
                .decode(PNG_B64)
                .unwrap()
        );
    }

    #[test]
    fn unavailable_history_image_reports_a_clear_error() {
        let error =
            load_image(crate::history::images::UNAVAILABLE, Path::new("/workspace")).unwrap_err();
        assert!(error.contains("unavailable"), "{error}");
        assert!(absolutize_image_path(
            crate::history::images::UNAVAILABLE,
            Path::new("/workspace")
        )
        .is_none());
    }

    #[test]
    fn data_url_accepts_wrapped_and_unpadded_base64() {
        let unpadded = PNG_B64.trim_end_matches('=');
        let wrapped = format!("{}\n  {}", &unpadded[..16], &unpadded[16..]);
        let url = format!("data:image/png;base64,{wrapped}");

        let (mime, payload) = load_image(&url, Path::new("/workspace")).unwrap();

        assert_eq!(mime, "image/png");
        assert_eq!(payload.len() % 4, 0);
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(payload)
                .unwrap(),
            base64::engine::general_purpose::STANDARD
                .decode(PNG_B64)
                .unwrap()
        );
    }

    #[test]
    fn agy_prompt_with_images_injects_marker_and_paths() {
        let empty = agy_prompt_with_images("plain prompt", &[], Path::new("/workspace"));
        assert_eq!(empty, "plain prompt");

        let prompt = agy_prompt_with_images(
            "describe this",
            &["/tmp/test.png".to_string(), "img.jpg".to_string()],
            Path::new("/workspace"),
        );
        assert!(prompt.starts_with("describe this\n\n<!-- ccgui:agy-image-attachments -->\n"));
        assert!(prompt.contains("<image path=\"/tmp/test.png\"></image>"));
        let joined = Path::new("/workspace").join("img.jpg");
        assert!(prompt.contains(&format!("<image path=\"{}\"></image>", joined.display())));
    }
}

/// Normalize an image reference to an absolute local path: trims, skips
/// `data:` URLs and empty refs (no file to reference), resolves externalized
/// history images to their stored original, strips a `file://` prefix, and
/// joins relative paths onto the workspace.
pub(crate) fn absolutize_image_path(raw: &str, workspace: &Path) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("data:") {
        return None;
    }
    if crate::history::images::is_ref(trimmed) {
        return crate::history::images::original_path(trimmed).ok();
    }
    let path = PathBuf::from(trimmed.trim_start_matches("file://"));
    Some(if path.is_absolute() {
        path
    } else {
        workspace.join(path)
    })
}

/// Resolve an image reference to its mime type and base64 payload.
pub fn load_image(raw: &str, workspace: &Path) -> Result<(String, String), String> {
    let (mime, bytes) = read_image(raw, workspace)?;
    Ok((mime, base64::engine::general_purpose::STANDARD.encode(bytes)))
}

fn read_image(raw: &str, workspace: &Path) -> Result<(String, Vec<u8>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty image reference".to_string());
    }
    if crate::history::images::is_ref(trimmed) {
        return crate::history::images::load_original(trimmed);
    }
    if let Some(rest) = trimmed.strip_prefix("data:") {
        let (meta, payload) = rest
            .split_once(',')
            .ok_or_else(|| "malformed data url".to_string())?;
        let mime = meta.strip_suffix(";base64").unwrap_or("image/png");
        let clean =
            normalize_base64(payload).ok_or_else(|| "invalid base64 payload".to_string())?;
        if clean.is_empty() {
            return Err("empty data url payload".to_string());
        }
        if !base64_fits_limit(clean.len()) {
            return Err("image data url exceeds 8MB".to_string());
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(clean.as_bytes())
            .map_err(|_| "invalid base64 payload".to_string())?;
        if bytes.len() > MAX_PASTED_IMAGE_BYTES {
            return Err("image data url exceeds 8MB".into());
        }
        return Ok((mime.to_string(), bytes));
    }
    let Some(path) = absolutize_image_path(trimmed, workspace) else {
        return Err("empty image reference".to_string());
    };
    // Confinement: only workspace files and sandboxed pasted images may be
    // read into a prompt — the refs arrive over IPC.
    let resolved = crate::files::canonicalize_lenient(&path)?;
    let workspace_ok = crate::files::canonicalize_lenient(workspace)
        .map(|root| resolved.starts_with(root))
        .unwrap_or(false);
    let pasted_ok = crate::files::canonicalize_lenient(&pasted_images_dir())
        .map(|root| resolved.starts_with(root))
        .unwrap_or(false);
    if !workspace_ok && !pasted_ok {
        return Err(format!(
            "image is outside the workspace and pasted-images sandbox: {}",
            path.display()
        ));
    }
    let meta = std::fs::metadata(&resolved)
        .map_err(|e| format!("stat image {}: {e}", resolved.display()))?;
    if !meta.is_file() || meta.len() == 0 {
        return Err("empty or invalid image file".into());
    }
    if meta.len() > MAX_PASTED_IMAGE_BYTES as u64 {
        return Err(format!("image {} exceeds 8MB", resolved.display()));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&resolved)
        .and_then(|file| file.take(MAX_PASTED_IMAGE_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("read image {}: {e}", resolved.display()))?;
    if bytes.len() > MAX_PASTED_IMAGE_BYTES {
        return Err(format!("image {} exceeds 8MB", resolved.display()));
    }
    let mime = match resolved
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => "image/png",
    };
    Ok((mime.to_string(), bytes))
}

// Bound the whole set, including file paths the CLI will encode itself.
// 384 KiB of image bytes takes about 512 KiB of base64.
const MAX_TURN_IMAGE_BYTES: usize = 384 * 1024;
const MAX_TURN_IMAGES: usize = 8;
const IMAGE_LIMIT_ERROR: &str = "send_images_too_large";

pub(super) fn prepare_turn_images(
    images: &[String],
    workspace: &Path,
    staging_dir: &Path,
) -> Result<(Vec<String>, usize), String> {
    use sha2::{Digest as _, Sha256};
    use std::collections::HashSet;

    let mut references = HashSet::new();
    let mut unique = Vec::new();
    for raw in images {
        let reference = raw.trim();
        if !reference.is_empty() && references.insert(reference) {
            if unique.len() == MAX_TURN_IMAGES {
                return Err(IMAGE_LIMIT_ERROR.into());
            }
            unique.push(reference);
        }
    }

    let mut digests = HashSet::new();
    let mut out = Vec::with_capacity(unique.len());
    let mut bytes_left = MAX_TURN_IMAGE_BYTES;
    let mut adjusted = 0;
    for (index, reference) in unique.iter().enumerate() {
        let (mime, bytes) = read_image(reference, workspace)?;
        if !digests.insert(Sha256::digest(&bytes)) {
            continue;
        }
        // Share what is left so one large attachment cannot consume the set.
        let allowance = bytes_left / (unique.len() - index);
        if bytes.len() > allowance {
            let (reduced, ext) = reduce_image(&bytes, allowance)?;
            adjusted += 1;
            bytes_left -= reduced.len();
            out.push(store_image_bytes_in(staging_dir, &reduced, ext)?);
        } else {
            bytes_left -= bytes.len();
            if reference.starts_with("data:") {
                let ext = match mime.as_str() {
                    "image/jpeg" => "jpg",
                    "image/gif" => "gif",
                    "image/webp" => "webp",
                    "image/png" => "png",
                    _ => return Err("unsupported image data URL".into()),
                };
                out.push(store_image_bytes_in(staging_dir, &bytes, ext)?);
            } else {
                out.push((*reference).to_string());
            }
        }
    }
    Ok((out, adjusted))
}

fn reduce_image(bytes: &[u8], allowance: usize) -> Result<(Vec<u8>, &'static str), String> {
    let image = crate::history::images::decode_oriented(bytes, Some(128 * 1024 * 1024)).ok_or(IMAGE_LIMIT_ERROR)?;
    let longest = image.width().max(image.height());
    let mut edge = longest.min(1536);
    loop {
        let view = if longest > edge {
            std::borrow::Cow::Owned(image.thumbnail(edge, edge))
        } else {
            std::borrow::Cow::Borrowed(&image)
        };
        let mut out = Vec::new();
        let ext = if view.has_alpha() {
            view.write_to(Cursor::new(&mut out), image::ImageFormat::Png)
                .map_err(|e| e.to_string())?;
            "png"
        } else {
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
                .encode_image(view.as_ref())
                .map_err(|e| e.to_string())?;
            "jpg"
        };
        if out.len() <= allowance {
            return Ok((out, ext));
        }
        if edge <= 128 {
            return Err(IMAGE_LIMIT_ERROR.into());
        }
        edge = (edge * 3 / 4).max(128);
    }
}

/// Claude stream-json stdin user message with image + text content blocks.
pub fn claude_stdin_message(
    prompt: &str,
    images: &[String],
    workspace: &Path,
) -> Result<String, String> {
    let mut content: Vec<Value> = Vec::new();
    for raw in images {
        let (mime, data) = load_image(raw, workspace)?;
        content.push(json!({
            "type": "image",
            "source": { "type": "base64", "media_type": mime, "data": data }
        }));
    }
    if !prompt.trim().is_empty() {
        content.push(json!({ "type": "text", "text": prompt }));
    }
    let message = json!({
        "type": "user",
        "message": { "role": "user", "content": content }
    });
    serde_json::to_string(&message).map_err(|e| e.to_string())
}

/// Kimi image injection: absolute path tags the CLI reads via ReadMediaFile.
/// Marker lets history parsing strip the instruction block.
pub const KIMI_IMAGE_MARKER: &str = "\n\n<!-- ccgui:kimi-image-attachments -->\n";

pub fn kimi_prompt_with_images(prompt: &str, images: &[String], workspace: &Path) -> String {
    let paths: Vec<PathBuf> = images
        .iter()
        .filter_map(|raw| absolutize_image_path(raw, workspace))
        .collect();
    if paths.is_empty() {
        return prompt.to_string();
    }
    let mut out = prompt.trim_end().to_string();
    out.push_str(KIMI_IMAGE_MARKER);
    out.push_str("The user attached the following image file(s). ");
    out.push_str("You MUST call ReadMediaFile on each path below before answering any question about visual content.\n");
    for (index, path) in paths.iter().enumerate() {
        out.push_str(&format!("{}. {}\n", index + 1, path.display()));
        out.push_str(&format!("<image path=\"{}\"></image>\n", path.display()));
    }
    out
}

/// MiniMax image injection: mcode's ACP advertises `promptCapabilities
/// .image: false` (live 0.5.1), so pictures travel as absolute paths the
/// agent reads with its own file tools. Marker lets history parsing strip
/// the instruction block.
pub const MINIMAX_IMAGE_MARKER: &str = "\n\n<!-- ccgui:minimax-image-attachments -->\n";

pub fn minimax_prompt_with_images(prompt: &str, images: &[String], workspace: &Path) -> String {
    let paths: Vec<PathBuf> = images
        .iter()
        .filter_map(|raw| absolutize_image_path(raw, workspace))
        .collect();
    if paths.is_empty() {
        return prompt.to_string();
    }
    let mut out = prompt.trim_end().to_string();
    out.push_str(MINIMAX_IMAGE_MARKER);
    out.push_str("The user attached the following image file(s). ");
    out.push_str("Read each path below with your file tools before answering any question about visual content.\n");
    for (index, path) in paths.iter().enumerate() {
        out.push_str(&format!("{}. {}\n", index + 1, path.display()));
        out.push_str(&format!("<image path=\"{}\"></image>\n", path.display()));
    }
    out
}

/// Antigravity image injection: absolute path tags the agent reads with its file tools.
/// Marker lets history parsing strip the instruction block.
pub const AGY_IMAGE_MARKER: &str = "\n\n<!-- ccgui:agy-image-attachments -->\n";

pub fn agy_prompt_with_images(prompt: &str, images: &[String], workspace: &Path) -> String {
    let paths: Vec<PathBuf> = images
        .iter()
        .filter_map(|raw| absolutize_image_path(raw, workspace))
        .collect();
    if paths.is_empty() {
        return prompt.to_string();
    }
    let mut out = prompt.trim_end().to_string();
    out.push_str(AGY_IMAGE_MARKER);
    out.push_str("The user attached the following image file(s). ");
    out.push_str("Read each path below with your read_file tool before answering any question about visual content.\n");
    for (index, path) in paths.iter().enumerate() {
        out.push_str(&format!("{}. {}\n", index + 1, path.display()));
        out.push_str(&format!("<image path=\"{}\"></image>\n", path.display()));
    }
    out
}

/// Grok ACP content blocks for `--prompt-file`; None when no images.
pub fn grok_prompt_json(
    prompt: &str,
    images: &[String],
    workspace: &Path,
) -> Result<Option<String>, String> {
    if images.iter().all(|i| i.trim().is_empty()) {
        return Ok(None);
    }
    let mut blocks: Vec<Value> = Vec::new();
    if !prompt.trim().is_empty() {
        blocks.push(json!({ "type": "text", "text": prompt }));
    }
    for raw in images {
        if raw.trim().is_empty() {
            continue;
        }
        let (mime, data) = load_image(raw, workspace)?;
        blocks.push(json!({ "type": "image", "mimeType": mime, "data": data }));
    }
    if blocks
        .iter()
        .all(|b| b.get("type").and_then(Value::as_str) != Some("text"))
    {
        blocks.insert(
            0,
            json!({ "type": "text", "text": "Please analyze the attached image(s)." }),
        );
    }
    serde_json::to_string(&blocks)
        .map(Some)
        .map_err(|e| e.to_string())
}
