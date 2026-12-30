use super::compression::compress_data_url;
use super::replay::{find_rollout_by_id, history_base};
use super::*;
use base64::Engine as _;
use image::{Rgb, RgbImage};
use std::io::Cursor;
use std::path::{Path, PathBuf};

pub(super) fn scratch(tag: &str) -> PathBuf {
    let temp = std::env::temp_dir()
        .canonicalize()
        .unwrap_or_else(|_| std::env::temp_dir());
    let dir = temp.join(format!(
        "ccgui-codex-image-budget-{tag}-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(dir.join("sessions/2026/11/24")).unwrap();
    dir
}

fn select_rollout(home: &Path, thread: &str, rollout: &Path) {
    let conn = rusqlite::Connection::open(home.join("state_7.sqlite")).unwrap();
    conn.execute(
        "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO threads (id, rollout_path) VALUES (?1, ?2)",
        rusqlite::params![thread, rollout.to_string_lossy()],
    )
    .unwrap();
}

fn session_meta(thread: &str) -> String {
    serde_json::json!({
        "type": "session_meta",
        "payload": { "id": thread }
    })
    .to_string()
        + "\n"
}

fn user_turn(text: &str) -> String {
    serde_json::json!({
        "type": "response_item",
        "payload": {
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_text", "text": text }]
        }
    })
    .to_string()
        + "\n"
}

fn rollback(turns: u32) -> String {
    serde_json::json!({
        "type": "event_msg",
        "payload": { "type": "thread_rolled_back", "num_turns": turns }
    })
    .to_string()
        + "\n"
}

fn noise_png(seed: u32, width: u32, height: u32) -> Vec<u8> {
    let image = RgbImage::from_fn(width, height, |x, y| {
        Rgb([
            ((x * 17 + y * 31 + seed * 13) % 256) as u8,
            ((x * 29 + y * 7 + seed * 47) % 256) as u8,
            ((x * 3 + y * 19 + seed * 61) % 256) as u8,
        ])
    });
    let mut png = Vec::new();
    image::DynamicImage::ImageRgb8(image)
        .write_to(Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    png
}

fn data_url(png: &[u8]) -> String {
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    )
}

fn rollout(images: &[Vec<u8>]) -> String {
    images
        .iter()
        .enumerate()
        .map(|(index, png)| {
            serde_json::json!({
                "timestamp": "2026-11-24T13:21:15.605Z",
                "ordinal": index,
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "id": format!("fco_{index}"),
                    "call_id": format!("call_{index}"),
                    "title": "本地截图",
                    "output": [{
                        "type": "input_image",
                        "image_url": data_url(png),
                        "detail": "high"
                    }]
                }
            })
            .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

fn user_rollout(images: &[Vec<u8>]) -> String {
    let content = images
        .iter()
        .map(|png| {
            serde_json::json!({
                "type": "input_image",
                "image_url": data_url(png),
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "type": "response_item",
        "payload": {
            "type": "message",
            "role": "user",
            "content": content,
        }
    })
    .to_string()
        + "\n"
}

fn image_urls(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .flat_map(|mut line| {
            let mut urls = Vec::new();
            visit_image_urls(&mut line, &mut |url| urls.push(url.clone()));
            urls
        })
        .collect()
}

fn line_ends(text: &str) -> Vec<usize> {
    text.match_indices('\n').map(|(at, _)| at).collect()
}

fn sibling_text(path: &Path) -> String {
    std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .collect()
}

fn backup_text(path: &Path) -> String {
    original_backup_files(path)
        .into_iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .collect()
}

fn png_data_url(image: image::DynamicImage) -> String {
    let mut png = Vec::new();
    image
        .write_to(Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    data_url(&png)
}

fn decode_url(url: &str) -> image::DynamicImage {
    let (_, payload) = url.split_once(',').unwrap();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .unwrap();
    image::load_from_memory(&bytes).unwrap()
}

fn four_images(first_seed: u32) -> String {
    rollout(
        &(first_seed..first_seed + 4)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>(),
    )
}

fn jpeg_noise(seed: u32, width: u32, height: u32, quality: u8) -> Vec<u8> {
    let image = RgbImage::from_fn(width, height, |x, y| {
        let n = (x.wrapping_mul(2_654_435_761)
            ^ y.wrapping_mul(40_503)
            ^ seed.wrapping_mul(2_246_822_519))
        .wrapping_mul(2_246_822_519);
        Rgb([(n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8])
    });
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(Cursor::new(&mut jpeg), quality)
        .encode_image(&image)
        .unwrap();
    jpeg
}

fn jpeg_small_noise(seed: u32, width: u32, height: u32, quality: u8) -> Vec<u8> {
    let image = RgbImage::from_fn(width, height, |x, y| {
        let n = (x.wrapping_mul(2_654_435_761)
            ^ y.wrapping_mul(40_503)
            ^ seed.wrapping_mul(2_246_822_519))
        .wrapping_mul(2_246_822_519);
        let scale =
            |raw: u8| -> u8 { (128 + ((i32::from(raw) - 128) * 60) / 255).clamp(0, 255) as u8 };
        Rgb([
            scale((n >> 24) as u8),
            scale((n >> 16) as u8),
            scale((n >> 8) as u8),
        ])
    });
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(Cursor::new(&mut jpeg), quality)
        .encode_image(&image)
        .unwrap();
    jpeg
}

fn jpeg_photo(seed: u32, width: u32, height: u32, quality: u8) -> Vec<u8> {
    let image = RgbImage::from_fn(width, height, |x, y| {
        let wave = (((x / 8 + y / 8 + seed) % 64) as i32 * 3) as u8;
        let grain = (x
            .wrapping_mul(1_103_515_245)
            .wrapping_add(y.wrapping_mul(12_345))
            .wrapping_add(seed.wrapping_mul(2_654_435_761))
            % 40) as u8;
        Rgb([
            wave.saturating_add(grain),
            wave.saturating_add(grain / 2),
            wave.saturating_sub(grain / 3),
        ])
    });
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(Cursor::new(&mut jpeg), quality)
        .encode_image(&image)
        .unwrap();
    jpeg
}

fn jpeg_rollout(images: &[Vec<u8>]) -> String {
    images
        .iter()
        .enumerate()
        .map(|(index, jpeg)| {
            serde_json::json!({
                "timestamp": "2026-11-24T13:21:15.605Z",
                "ordinal": index,
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "id": format!("fco_{index}"),
                    "call_id": format!("call_{index}"),
                    "title": "本地截图",
                    "output": [{
                        "type": "input_image",
                        "image_url": format!(
                            "data:image/jpeg;base64,{}",
                            base64::engine::general_purpose::STANDARD.encode(jpeg)
                        ),
                        "detail": "high"
                    }]
                }
            })
            .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

fn compaction_with_images(images: &[Vec<u8>]) -> String {
    let replacement_history = images
        .iter()
        .enumerate()
        .map(|(index, png)| {
            serde_json::json!({
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_image",
                    "image_url": data_url(png),
                }],
                "ordinal": index,
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "type": "compacted",
        "payload": {
            "message": "summary",
            "replacement_history": replacement_history,
        }
    })
    .to_string()
        + "\n"
}

const ONE_RETAINED: ImageBudget = ImageBudget {
    max_chars: 2 * 1024 * 1024,
    retained_chars: 100,
    retained_count: 1,
    max_edge: 640,
    quality: 78,
};

mod compaction;
mod forks;
mod recovery;
mod retention;
mod selection;
mod stream;
