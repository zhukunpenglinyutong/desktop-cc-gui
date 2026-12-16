use serde_json::Value;
use std::io::{BufRead, Read};
use std::path::Path;

// A rollout is a local append-only log, and resuming it gives the CLI access
// to that history even when resume replies omit turns. Count the whole copied
// prefix conservatively, including developer messages and compaction records.
const MAX_NATIVE_REPLAY_BYTES: u64 = 128 * 1024;
pub(super) const USE_BOUNDED_REPLAY: &str = "rewind_native_context_too_large";

/// Check the exact prefix to copy. Return a finite line count even at the tip
/// so a later append cannot enlarge the checked history.
pub(super) fn bounded_native_prefix(
    engine: &str,
    path: &Path,
    keep: usize,
) -> Result<usize, String> {
    let mut reader =
        crate::history::open_line_reader(engine, path)?.take(MAX_NATIVE_REPLAY_BYTES + 1);
    let mut line = Vec::new();
    for index in 0..keep {
        line.clear();
        let bytes = reader
            .read_until(b'\n', &mut line)
            .map_err(|e| e.to_string())?;
        if bytes == 0 {
            return Ok(index);
        }
        if reader.limit() == 0 {
            return Err(USE_BOUNDED_REPLAY.into());
        }
        if let Ok(value) = serde_json::from_slice::<Value>(&line) {
            if references_more_history(&value) {
                return Err(USE_BOUNDED_REPLAY.into());
            }
        }
    }
    Ok(keep)
}

fn references_more_history(record: &Value) -> bool {
    // A Codex fork can point at a parent's history. Likewise, an image path,
    // blob or URL may be several MB when the CLI resolves it during replay.
    match record {
        Value::Object(fields) => {
            let declares_image = matches!(
                record.get("type").and_then(Value::as_str),
                Some("image" | "input_image" | "output_image" | "image_url" | "image_ref")
            );
            declares_image
                || fields.iter().any(|(key, value)| {
                    (matches!(key.as_str(), "history_base" | "image_url" | "imageUrl")
                        && !value.is_null())
                        || (matches!(key.as_str(), "images" | "local_images" | "pasted_images")
                            && value.as_array().is_some_and(|images| !images.is_empty()))
                        || references_more_history(value)
                })
        }
        Value::Array(items) => items.iter().any(references_more_history),
        Value::String(text) => {
            text.starts_with("data:image/")
                || text.starts_with("blob:sha256:")
                || text.starts_with("<persisted-output>")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("ccgui-replay-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn tiny_rollouts_with_external_history_or_media_take_the_bounded_path() {
        let dir = scratch_dir();
        let path = dir.join("rollout.jsonl");
        for record in [
            r#"{"type":"session_meta","payload":{"history_base":{"thread_id":"parent"}}}"#,
            r#"{"type":"response_item","payload":{"type":"message","content":[{"type":"input_image","image_url":"file.png"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"image","source":{"type":"url","url":"image.png"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"<persisted-output>file</persisted-output>"}]}}"#,
        ] {
            std::fs::write(&path, record).unwrap();
            assert_eq!(
                bounded_native_prefix("codex", &path, usize::MAX).unwrap_err(),
                USE_BOUNDED_REPLAY
            );
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn dsh_rewind_budget_counts_decompressed_transcript_bytes() {
        let dir = scratch_dir();
        let path = dir.join("session.v1.jsonl.zstd");
        let large = "q".repeat(3 * MAX_NATIVE_REPLAY_BYTES as usize);
        let body = format!("{{}}\n{{\"output\":\"{large}\"}}\n");
        let compressed = zstd::stream::encode_all(body.as_bytes(), 1).unwrap();
        assert!(compressed.len() < MAX_NATIVE_REPLAY_BYTES as usize);
        std::fs::write(&path, compressed).unwrap();
        assert_eq!(bounded_native_prefix("dsh", &path, 1).unwrap(), 1);
        assert_eq!(
            bounded_native_prefix("dsh", &path, usize::MAX).unwrap_err(),
            USE_BOUNDED_REPLAY
        );
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }
}
