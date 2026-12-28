use super::{ImageBudget, SMALL_JPEG_RECOMPRESS_FLOOR};

use base64::Engine as _;
use std::io::Cursor;

fn encode_jpeg(image: &image::DynamicImage, edge: u32, quality: u8) -> Option<Vec<u8>> {
    let resized = if image.width() > edge || image.height() > edge {
        image.thumbnail(edge, edge)
    } else {
        image.clone()
    };
    // Codex shows JPEGs without an alpha channel. Composite transparent pixels
    // over white instead of turning them black.
    let rgba = resized.to_rgba8();
    let mut prepared = image::RgbImage::new(rgba.width(), rgba.height());
    for (x, y, pixel) in rgba.enumerate_pixels() {
        let alpha = u32::from(pixel[3]);
        let blend = |channel: u8| -> u8 {
            ((u32::from(channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8
        };
        prepared.put_pixel(
            x,
            y,
            image::Rgb([blend(pixel[0]), blend(pixel[1]), blend(pixel[2])]),
        );
    }
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(Cursor::new(&mut bytes), quality)
        .encode_image(&prepared)
        .ok()?;
    (!bytes.is_empty()).then_some(bytes)
}

#[cfg(test)]
pub(super) fn compress_data_url(raw: &str, budget: ImageBudget) -> Option<String> {
    compress_to_target(raw, budget, super::STALE_JPEG_TARGET_BYTES)
}

pub(super) fn compress_to_target(
    raw: &str,
    budget: ImageBudget,
    target_bytes: usize,
) -> Option<String> {
    let rest = raw.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let mut parts = meta.split(';');
    let mime = parts.next()?;
    if !(mime.starts_with("image/") || mime == "application/octet-stream")
        || !parts.any(|part| part.eq_ignore_ascii_case("base64"))
    {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(payload.trim())
        .ok()?;
    // A small original is still worth considering if many such images add
    // up. Mark our output with a JPEG comment, not a guessed byte threshold.
    // Even a cold retry with an impossible budget must not degrade it again.
    const MARK: &[u8] = b"\xff\xfe\x00\x0aCCGUI-v1";
    if decoded.get(2..).is_some_and(|rest| rest.starts_with(MARK)) {
        return None;
    }
    let image = image::load_from_memory(&decoded).ok()?;
    let mut best: Option<Vec<u8>> = None;
    let mut last = None;
    let first = if mime.eq_ignore_ascii_case("image/jpeg")
        && decoded.len() <= SMALL_JPEG_RECOMPRESS_FLOOR
    {
        (384, 60)
    } else if target_bytes < 128 * 1024 {
        (512, 68)
    } else {
        (budget.max_edge, budget.quality)
    };
    // Encode each candidate from the original. Only the final choice is ever
    // written or backed up, regardless of how many sizes we try in memory.
    for (edge, quality) in [
        first,
        (640, 72),
        (512, 68),
        (384, 60),
        (320, 56),
        (256, 52),
        (192, 48),
        (128, 42),
        (96, 36),
    ] {
        let candidate = (edge.min(budget.max_edge), quality.min(budget.quality));
        if edge > first.0 || last == Some(candidate) {
            continue;
        }
        last = Some(candidate);
        let Some(encoded) = encode_jpeg(&image, candidate.0, candidate.1) else {
            continue;
        };
        if encoded.len() + MARK.len() >= decoded.len()
            || best.as_ref().is_some_and(|b| b.len() <= encoded.len())
        {
            continue;
        }
        let fits = encoded.len() + MARK.len() <= target_bytes;
        best = Some(encoded);
        if fits {
            break;
        }
    }
    let mut best = best?;
    best.splice(2..2, MARK.iter().copied());
    let replacement = format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(best)
    );
    (replacement.len() < raw.len()).then_some(replacement)
}
