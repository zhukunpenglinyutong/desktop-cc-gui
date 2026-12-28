use super::cache::read_cached_local_catalog;
use super::*;

mod defaults;
mod dsh_catalog;
mod local_cache;
mod pi_fallback;
mod probe_budget;

#[test]
fn codex_validation_requires_a_current_probe() {
    let invalid = codex::parse_codex_models_json("invalid");
    assert!(resolve_codex_probe(invalid, true).is_err());
    assert!(resolve_codex_probe(Err("exit 1".into()), true).is_err());
    let (fallback, cacheable) = resolve_codex_probe(Err("exit 1".into()), false).unwrap();
    assert!(!fallback.authoritative && !cacheable);
    for level in ["persistent", "high", "persistent"] {
        let output = serde_json::json!({"models": [{
            "slug": "test-model", "visibility": "list",
            "supported_reasoning_levels": [{"effort": level}]
        }]});
        let probe = codex::parse_codex_models_json(&output.to_string());
        let (catalog, cacheable) = resolve_codex_probe(probe, true).unwrap();
        assert!(cacheable && catalog.authoritative);
        assert_eq!(catalog.supported_reasoning_efforts["test-model"], [level]);
    }
}
