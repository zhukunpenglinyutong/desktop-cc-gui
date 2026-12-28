use super::*;

use crate::history::extract::opencode::opencode_message_rows;
use base64::Engine as _;
#[test]
fn image_only_turns_count_in_summaries_without_loading_the_payload() {
    use serde_json::json;
    let claude = json!({"type":"user","message":{"role":"user","content":[
        {"type":"image","source":{"data":"aGk="}}
    ]}});
    let pi = json!({"type":"message","message":{"role":"user","content":[
        {"type":"image","data":"aGk="}
    ]}});
    let buddy = json!({"type":"message","role":"user","content":[
        {"type":"input_image","image_url":"data:image/png;base64,aGk="}
    ]});
    let codex = json!({"type":"response_item","payload":buddy});
    let check = |engine: &str, rows: LineRows| {
        assert_eq!(rows.len(), 1, "{engine}");
        assert!(rows[0].images.is_empty(), "{engine} loaded image data");
        let mut acc = ScanAcc::default();
        for row in rows {
            acc.accept(normalize_extracted_row(row, &HashSet::new()).unwrap());
        }
        let summary = acc.finish();
        assert_eq!(summary.message_count, 1, "{engine}");
        assert!(
            summary.title.is_empty() && summary.preview.is_empty(),
            "{engine}"
        );
    };
    for (engine, line) in [
        ("codex", &codex),
        ("claude", &claude),
        ("qoder", &claude),
        ("pi", &pi),
        ("omp", &pi),
        ("codebuddy", &buddy),
    ] {
        check(engine, extractor_for(engine, ImageMode::SkipDataUrls)(line));
    }
    check(
        "opencode",
        opencode_message_rows(
            &json!({"role":"user"}),
            &[json!({"type":"file","mime":"image/png","url":"data:image/png;base64,aGk="})],
            ImageMode::SkipDataUrls,
            &HashSet::new(),
        ),
    );
    let mut empty = codex;
    empty["payload"]["content"][0]["image_url"] = json!("");
    assert!(extract_codex_line(&empty, ImageMode::SkipDataUrls).is_empty());
}

#[test]
fn claude_user_image_block_becomes_data_url() {
    let line: Value = serde_json::json!({
        "type": "user",
        "timestamp": "2026-09-05T11:12:16.469Z",
        "message": {
            "role": "user",
            "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGk="}},
                {"type": "text", "text": "这是什么?"}
            ]
        }
    });
    let rows = extract_claude_line(&line, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text, "这是什么?");
    assert_eq!(rows[0].images, ["data:image/png;base64,aGk="]);

    // Image-only message still yields a row.
    let image_only: Value = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "eGk="}}
            ]
        }
    });
    let rows = extract_claude_line(&image_only, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].images, ["data:image/jpeg;base64,eGk="]);
}

#[test]
fn pi_user_image_part_becomes_data_url() {
    let line: Value = serde_json::json!({
        "type": "message",
        "timestamp": "2026-09-05T11:12:16.469Z",
        "message": {
            "role": "user",
            "content": [
                {"type": "image", "data": "aGk=", "mimeType": "image/webp"},
                {"type": "text", "text": "look"}
            ]
        }
    });
    let rows = extract_pi_family_line("pi", &line, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text, "look");
    assert_eq!(rows[0].images, ["data:image/webp;base64,aGk="]);
}

/// omp writes `blob:sha256:<hex>` where pi writes inline base64 (every
/// image the app sends over the rpc prompt lands there). The referenced
/// bytes must come back as a renderable data URL — the bug this guards was
/// the reference itself being wrapped as payload, so the reopened session
/// showed a broken image.
#[test]
fn omp_blob_image_ref_resolves_against_the_cli_blob_store() {
    let agent = blob_scratch("resolve");
    let _env = BlobDirGuard::set(&agent);
    // A real 1x1 PNG: the assertion below compares bytes, so the fixture
    // must be a decodable image rather than a header prefix.
    let png = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=")
            .unwrap();
    let hash = "82ec3bc7b7179684ad63fdc690fc17a776f7a1cd208a58d0862c262859cfa562";
    let blobs = agent.join("blobs");
    std::fs::create_dir_all(&blobs).unwrap();
    std::fs::write(blobs.join(hash), &png).unwrap();

    let line: Value = serde_json::json!({
        "type": "message",
        "timestamp": "2026-10-16T08:42:05.620Z",
        "message": {
            "role": "user",
            "content": [
                {"type": "text", "text": "关掉客户端再打开"},
                {"type": "image", "data": format!("blob:sha256:{hash}"), "mimeType": "image/png"}
            ]
        }
    });
    let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text, "关掉客户端再打开");
    let url = rows[0].images.first().expect("resolved image").clone();
    let payload = url
        .strip_prefix("data:image/png;base64,")
        .expect("data URL payload");
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap(),
        png
    );

    // The extension-suffixed sibling a pruned store may keep still works.
    std::fs::remove_file(blobs.join(hash)).unwrap();
    std::fs::write(blobs.join(format!("{hash}.png")), png).unwrap();
    let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].images[0].starts_with("data:image/png;base64,"));
}

/// A reference that cannot be resolved must yield no image at all: the
/// alternative (wrapping the reference as base64) is what rendered broken.
#[test]
fn unresolvable_blob_refs_yield_no_image_instead_of_a_broken_data_url() {
    let agent = blob_scratch("missing");
    let _env = BlobDirGuard::set(&agent);
    let hash = "f".repeat(64);

    for data in [
        // Blob file absent (swept / GC'd store, remote session transcript).
        format!("blob:sha256:{hash}"),
        // Not a bare digest: a relative or suffixed id must never reach
        // the filesystem.
        "blob:sha256:../../../../etc/passwd".to_string(),
        "blob:sha256:".to_string(),
    ] {
        let line: Value = serde_json::json!({
            "type": "message",
            "timestamp": "2026-10-16T08:42:05.620Z",
            "message": {
                "role": "user",
                "content": [
                    {"type": "text", "text": "text only"},
                    {"type": "image", "data": data, "mimeType": "image/png"}
                ]
            }
        });
        let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
        assert_eq!(rows.len(), 1, "text still renders for {data}");
        assert!(rows[0].images.is_empty(), "no image for {data}");
    }
}

/// The scan path never builds image payloads, blob refs included: the
/// sidebar counts the row without reading any image bytes.
#[test]
fn scan_mode_skips_blob_refs_entirely() {
    let agent = blob_scratch("scan");
    let _env = BlobDirGuard::set(&agent);
    let hash = "82ec3bc7b7179684ad63fdc690fc17a776f7a1cd208a58d0862c262859cfa562";
    let blobs = agent.join("blobs");
    std::fs::create_dir_all(&blobs).unwrap();
    std::fs::write(blobs.join(hash), [0u8; 8]).unwrap();

    let line: Value = serde_json::json!({
        "type": "message",
        "timestamp": "2026-10-16T08:42:05.620Z",
        "message": {
            "role": "user",
            "content": [
                {"type": "text", "text": "count me"},
                {"type": "image", "data": format!("blob:sha256:{hash}"), "mimeType": "image/png"}
            ]
        }
    });
    let rows = extract_pi_family_line("omp", &line, ImageMode::SkipDataUrls);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].images.is_empty());
}

fn blob_scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ccgui-blob-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Steer `PI_CODING_AGENT_DIR` (what the CLI and `agent_dir` both read)
/// at a scratch agent dir for the duration of a test. Held under the
/// crate-wide env lock: HOME-steering tests elsewhere share it, since two
/// tests mutating engine-home env in parallel would clobber each other.
struct BlobDirGuard {
    _lock: parking_lot::MutexGuard<'static, ()>,
    prev: Option<std::ffi::OsString>,
}

impl BlobDirGuard {
    fn set(agent: &Path) -> Self {
        let lock = crate::paths::HOME_ENV_LOCK.lock();
        let prev = std::env::var_os("PI_CODING_AGENT_DIR");
        std::env::set_var("PI_CODING_AGENT_DIR", agent);
        Self { _lock: lock, prev }
    }
}

impl Drop for BlobDirGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(value) => std::env::set_var("PI_CODING_AGENT_DIR", value),
            None => std::env::remove_var("PI_CODING_AGENT_DIR"),
        }
    }
}

#[test]
fn codex_input_image_part_is_collected() {
    let line: Value = serde_json::json!({
        "type": "response_item",
        "timestamp": "2026-09-05T11:12:16.469Z",
        "payload": {
            "type": "message",
            "role": "user",
            "content": [
                {"type": "input_image", "image_url": "data:image/png;base64,aGk="},
                {"type": "input_text", "text": "see this"}
            ]
        }
    });
    let rows = extract_codex_line(&line, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text, "see this");
    assert_eq!(rows[0].images, ["data:image/png;base64,aGk="]);
}
