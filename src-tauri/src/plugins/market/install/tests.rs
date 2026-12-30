use super::super::{compute_updates, fetch_index_entries, installed_updatable_versions};
use super::*;

#[test]
fn asset_name_rejects_traversal() {
    assert!(is_valid_asset_name("main.js"));
    assert!(is_valid_asset_name("styles.css"));
    assert!(!is_valid_asset_name("../evil"));
    assert!(!is_valid_asset_name("assets/logo.png"));
    assert!(!is_valid_asset_name(".."));
    assert!(!is_valid_asset_name(""));
}

#[test]
fn marketplace_artwork_targets_a_safe_relative_manifest_path() {
    let target =
        |raw: &str| local_artwork_path(&serde_json::json!({ "icon": raw })).unwrap_or_default();
    assert_eq!(target("docs/icon.png"), "docs/icon.png");
    assert_eq!(target(" icon.png "), "icon.png");
    // Remote artwork loads from the webview directly — never materialized.
    assert_eq!(target("https://example.com/icon.png"), "");
    // Traversal, non-image extensions and query/hash are refused.
    assert_eq!(target("../evil.png"), "");
    assert_eq!(target("/etc/passwd"), "");
    assert_eq!(target("docs\\icon.png"), "");
    assert_eq!(target("main.js"), "");
    assert_eq!(target("docs/icon.png?v=2"), "");
    assert_eq!(target(""), "");
    // A manifest without a string icon declares no local target.
    assert_eq!(local_artwork_path(&serde_json::json!({})), None);
    assert_eq!(local_artwork_path(&serde_json::json!({ "icon": 7 })), None);
}

#[test]
fn write_artwork_creates_nested_directories_and_keeps_bytes() {
    let scratch = crate::plugins::test_support::Scratch::new();
    let root = scratch.path("plugin");
    write_artwork(&root, "docs/icon.png", b"\x89PNG bytes").unwrap();
    assert_eq!(
        std::fs::read(root.join("docs/icon.png")).unwrap(),
        b"\x89PNG bytes"
    );
    // The helper re-validates on its own: nothing escapes the root.
    assert!(write_artwork(&root, "../escape.png", b"x").is_err());
    assert!(write_artwork(&root, "docs/icon.svg", b"<svg/>").is_ok());
    assert!(write_artwork(&root, "icon.png?x=1", b"x").is_err());
}

/// Live end-to-end smoke against the real index and release: fetch the
/// index, download react-doctor's pinned assets, verify the digests, and
/// run the full install transaction into a throwaway HOME. Network-dependent
/// and excluded from the default suite; run explicitly with
/// `cargo test plugins::market -- --ignored`.
#[tokio::test]
#[ignore = "hits the live GitHub index"]
async fn live_index_install_smoke() {
    struct NoopEmit;
    impl crate::event_sink::Emit for NoopEmit {
        fn emit_json(&self, _name: &str, _raw_json: &str) {}
    }
    let sink = crate::event_sink::EventSink::new(Arc::new(NoopEmit));

    let entries = fetch_index_entries().await.expect("index fetch");
    assert!(
        !entries.is_empty(),
        "the live index should list at least one plugin"
    );
    // react-doctor is the reference row for artwork materialization: its
    // release manifest declares docs/icon.png. Fall back to the first row
    // so the smoke still covers plain installs if it ever disappears.
    let entry = entries
        .iter()
        .find(|entry| entry.info.id == "react-doctor")
        .unwrap_or(&entries[0]);
    let id = entry.info.id.clone();

    // Full pipeline: index lookup → asset download → SHA-256 verify →
    // manifest cross-check → staging/backup transaction → state record.
    let scratch = crate::plugins::test_support::Scratch::new();
    let plugins_dir = scratch.path("plugins");
    let state_path = scratch.path("plugins.json");
    let info = install_from_marketplace_at(&plugins_dir, &state_path, &sink, &id)
        .await
        .expect("live marketplace install");
    assert_eq!(info.id, id);
    assert_eq!(info.source, "marketplace");
    assert!(info.enabled);
    assert!(plugins_dir.join(&id).join("manifest.json").is_file());

    // Declared brand artwork lands where the panel-tab fallback reads it:
    // release bundles carry no docs/ tree of their own, so the install
    // mirrors the index image to the manifest-declared path.
    let installed: serde_json::Value = serde_json::from_slice(
        &std::fs::read(plugins_dir.join(&id).join("manifest.json")).unwrap(),
    )
    .unwrap();
    if let Some(rel) = local_artwork_path(&installed) {
        assert!(
            entry.info.icon.is_some(),
            "{id} declares {rel:?} but the index carries no artwork to materialize"
        );
        let artwork = plugins_dir.join(&id).join(&rel);
        assert!(artwork.is_file(), "{id}: {rel} should be materialized");
        assert!(std::fs::metadata(&artwork).unwrap().len() > 0);
    }

    // The record carries the manifest version and permissions.
    let state = crate::plugins::state::read_state(&state_path).unwrap();
    let record = &state.plugins[&id];
    assert_eq!(record.source, "marketplace");
    assert_eq!(record.version, info.version);

    // Update check against the same install: no update row right after
    // installing the latest indexed version.
    let updates = compute_updates(
        entries
            .iter()
            .map(|entry| (entry.info.id.as_str(), entry.info.version.as_str())),
        installed_updatable_versions(&plugins_dir, &state.plugins).into_iter(),
    );
    assert!(
        updates.is_empty(),
        "fresh install is up to date: {updates:?}"
    );
}

#[test]
fn invalid_release_bytes_are_rejected_before_staging() {
    let bytes = b"offline release".to_vec();
    let expected = format!("{:X}", sha2::Sha256::digest(&bytes));
    let error = verify_download("manifest.json", &expected, b"changed".to_vec()).unwrap_err();
    assert!(error.contains("SHA-256 mismatch"));
    assert_eq!(
        verify_download("manifest.json", &expected, bytes.clone()).unwrap(),
        bytes
    );
}
