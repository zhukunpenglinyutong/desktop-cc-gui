use super::super::http::authorize_http_url;
use super::super::{plugin_agent_run_id, plugin_owns_run_id, tests::grants};
use super::*;
/// packages/plugin-sdk/spec/permissions.json — the single source of
/// truth shared with the SDK and the template's validate-manifest.mjs;
/// all three run the same vectors so drift fails here.
const PERMISSIONS_SPEC: &str =
    include_str!("../../../../packages/plugin-sdk/spec/permissions.json");

fn spec() -> serde_json::Value {
    serde_json::from_str(PERMISSIONS_SPEC).expect("permissions spec JSON is valid")
}

#[test]
fn workspace_grants_gate() {
    let wsl_meta =
        serde_json::json!({"wsl": {"host": "10.0.0.2", "user": "d", "distro": "Ubuntu"}});
    let plain_meta = serde_json::json!({"note": "x"});
    // 无 host:workspace → 一律拒
    assert!(require_workspace_grants(&grants(&[]), "p", None).is_err());
    assert!(require_workspace_grants(&grants(&["host:session"]), "p", None).is_err());
    // 有 host:workspace → 无 meta / 非 wsl meta 放行
    let base = grants(&["host:workspace"]);
    assert!(require_workspace_grants(&base, "p", None).is_ok());
    assert!(require_workspace_grants(&base, "p", Some(&plain_meta)).is_ok());
    // wsl meta 必须另有 host:workspace:remote(出站 + 远程执行导向)
    assert!(require_workspace_grants(&base, "p", Some(&wsl_meta)).is_err());
    let remote = grants(&["host:workspace", "host:workspace:remote"]);
    assert!(require_workspace_grants(&remote, "p", Some(&wsl_meta)).is_ok());
}
#[test]
fn network_grant_shapes_match_spec() {
    let spec = spec();
    let shapes = &spec["networkGrantShapes"];
    for valid in shapes["valid"].as_array().unwrap() {
        let permission = valid.as_str().unwrap();
        assert!(
            is_valid_network_grant(permission),
            "spec-valid: {permission}"
        );
    }
    for invalid in shapes["invalid"].as_array().unwrap() {
        let permission = invalid.as_str().unwrap();
        assert!(
            !is_valid_network_grant(permission),
            "spec-invalid: {permission}"
        );
    }
}

#[test]
fn network_allow_vectors_match_spec() {
    let spec = spec();
    for (i, vector) in spec["networkAllow"].as_array().unwrap().iter().enumerate() {
        let grants: Vec<String> = vector["grants"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g.as_str().unwrap().to_string())
            .collect();
        let url = vector["url"].as_str().unwrap();
        let expected = vector["allowed"].as_bool().unwrap();
        // The same gate plugin_http_request applies: parse the url,
        // scheme must be http/https, then host + port_or_known_default
        // against the grants.
        let allowed = reqwest::Url::parse(url)
            .ok()
            .is_some_and(|u| authorize_http_url(&grants, "p", &u).is_ok());
        assert_eq!(allowed, expected, "networkAllow[{i}]: {grants:?} vs {url}");
    }
}

#[test]
fn exec_grant_shapes_match_spec() {
    let spec = spec();
    let shapes = &spec["execGrantShapes"];
    for valid in shapes["valid"].as_array().unwrap() {
        let permission = valid.as_str().unwrap();
        assert!(is_valid_exec_grant(permission), "spec-valid: {permission}");
    }
    for invalid in shapes["invalid"].as_array().unwrap() {
        let permission = invalid.as_str().unwrap();
        assert!(
            !is_valid_exec_grant(permission),
            "spec-invalid: {permission}"
        );
    }
}

#[test]
fn exec_allow_vectors_match_spec() {
    let spec = spec();
    for (i, vector) in spec["execAllow"].as_array().unwrap().iter().enumerate() {
        let grants: Vec<String> = vector["grants"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g.as_str().unwrap().to_string())
            .collect();
        let bin = vector["bin"].as_str().unwrap();
        let expected = vector["allowed"].as_bool().unwrap();
        assert_eq!(
            exec_grant_allows(&grants, bin),
            expected,
            "execAllow[{i}]: {grants:?} vs {bin}"
        );
    }
}

#[test]
fn network_grant_matches_host_case_insensitively() {
    let g = grants(&["network:Example.COM"]);
    assert!(network_grant_allows(&g, "example.com", Some(443)));
    assert!(network_grant_allows(&g, "EXAMPLE.COM", Some(443)));
    // Grant host is matched exactly, including its literal dots.
    assert!(!network_grant_allows(&g, "examplecom", Some(443)));
}

#[test]
fn network_grant_without_port_allows_any_port() {
    let g = grants(&["network:127.0.0.1"]);
    assert!(network_grant_allows(&g, "127.0.0.1", Some(80)));
    assert!(network_grant_allows(&g, "127.0.0.1", Some(7680)));
    assert!(network_grant_allows(&g, "127.0.0.1", None));
}

#[test]
fn network_grant_single_port_matches_exactly() {
    let g = grants(&["network:127.0.0.1:7680"]);
    assert!(network_grant_allows(&g, "127.0.0.1", Some(7680)));
    assert!(!network_grant_allows(&g, "127.0.0.1", Some(7681)));
    assert!(!network_grant_allows(&g, "127.0.0.1", None));
}

#[test]
fn network_grant_port_range_is_inclusive() {
    let g = grants(&["network:127.0.0.1:7680-7690"]);
    assert!(network_grant_allows(&g, "127.0.0.1", Some(7680)));
    assert!(network_grant_allows(&g, "127.0.0.1", Some(7690)));
    assert!(network_grant_allows(&g, "127.0.0.1", Some(7685)));
    assert!(!network_grant_allows(&g, "127.0.0.1", Some(7679)));
    assert!(!network_grant_allows(&g, "127.0.0.1", Some(7691)));
}

#[test]
fn network_grant_rejects_undeclared_and_spoofed_hosts() {
    let g = grants(&["network:example.com"]);
    // Undeclared host.
    assert!(!network_grant_allows(&g, "other.com", Some(443)));
    // Subdomains are never implied.
    assert!(!network_grant_allows(&g, "api.example.com", Some(443)));
    // Suffix spoofing.
    assert!(!network_grant_allows(&g, "example.com.evil.com", Some(443)));
    assert!(!network_grant_allows(&g, "notexample.com", Some(443)));
    // No grants at all.
    assert!(!network_grant_allows(&[], "example.com", Some(443)));
}

#[test]
fn network_none_grants_nothing() {
    let g = grants(&["network:none"]);
    assert!(!network_grant_allows(&g, "none", Some(80)));
    assert!(!network_grant_allows(&g, "example.com", Some(80)));
}

#[test]
fn network_grant_shape_validation() {
    assert!(is_valid_network_grant("network:127.0.0.1"));
    assert!(is_valid_network_grant("network:api.example.com:8443"));
    assert!(is_valid_network_grant("network:127.0.0.1:7680-7690"));
    assert!(!is_valid_network_grant("network:none")); // base permission, not a grant
    assert!(!is_valid_network_grant("network:"));
    assert!(!is_valid_network_grant("network:bad host"));
    assert!(!is_valid_network_grant("network:*.example.com"));
    assert!(!is_valid_network_grant("network:host:abc"));
    assert!(!is_valid_network_grant("network:host:99999")); // > u16
    assert!(!is_valid_network_grant("network:host:0")); // ports are 1..=65535
    assert!(!is_valid_network_grant("network:host:0-80"));
    assert!(!is_valid_network_grant("network:host:90-80")); // inverted range
    assert!(!is_valid_network_grant("network:host:1-2-3"));
    assert!(!is_valid_network_grant("network:host:"));
    assert!(!is_valid_network_grant("example.com")); // missing prefix
}

#[test]
fn exec_grant_shape_validation() {
    assert!(plugin_owns_run_id(
        "release-poster",
        "pa-release-poster-abc123"
    ));
    assert!(!plugin_owns_run_id(
        "release-poster",
        "pa-other-plugin-abc123"
    ));
    assert!(!plugin_owns_run_id("release-poster", "run-abc123"));
    assert!(is_valid_exec_grant("exec:npm"));
    assert!(is_valid_exec_grant("exec:tokentracker-cli"));
    assert!(is_valid_exec_grant("exec:tool_v2.1"));
    assert!(!is_valid_exec_grant("exec:"));
    assert!(!is_valid_exec_grant("exec:../evil"));
    assert!(!is_valid_exec_grant("exec:/bin/sh"));
    assert!(!is_valid_exec_grant("exec:a b"));
    assert!(!is_valid_exec_grant("exec:C:\\tool"));
    assert!(!is_valid_exec_grant("npm")); // missing prefix
}

#[test]
fn agent_request_id_is_exact_ascii_hex_and_preserves_caller_identity() {
    let request = "0123456789abcdefABCDEF0123456789";
    assert_eq!(
        plugin_agent_run_id("relay", Some(request)).unwrap(),
        format!("pa-relay-{request}")
    );
    for invalid in [
        "".to_string(),
        "a".repeat(31),
        "a".repeat(33),
        "g".repeat(32),
        "é".repeat(16),
        format!(" {}", "a".repeat(31)),
        format!("{}-", "a".repeat(31)),
    ] {
        assert!(
            plugin_agent_run_id("relay", Some(&invalid)).is_err(),
            "{invalid:?}"
        );
    }
    let generated = plugin_agent_run_id("relay", None).unwrap();
    let suffix = generated.strip_prefix("pa-relay-").unwrap();
    assert_eq!(suffix.len(), 32);
    assert!(suffix.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_ne!(generated, plugin_agent_run_id("relay", None).unwrap());
}

#[test]
fn exec_grant_matches_bin_exactly() {
    let g = grants(&["exec:npm"]);
    assert!(exec_grant_allows(&g, "npm"));
    assert!(!exec_grant_allows(&g, "npm2"));
    assert!(!exec_grant_allows(&g, "./npm"));
    assert!(!exec_grant_allows(&[], "npm"));
}

#[test]
fn gate_errors_name_plugin_and_missing_grant() {
    let g = grants(&["storage"]);
    let error = require_network_grant(&g, "usage-stats", "127.0.0.1", Some(7680)).unwrap_err();
    assert!(error.contains("usage-stats"), "{error}");
    assert!(error.contains("127.0.0.1:7680"), "{error}");

    let error = require_exec_grant(&g, "usage-stats", "npm").unwrap_err();
    assert!(error.contains("usage-stats"), "{error}");
    assert!(error.contains("exec:npm"), "{error}");

    let error = require_enabled("usage-stats", false).unwrap_err();
    assert!(error.contains("usage-stats"), "{error}");
    assert!(error.contains("disabled"), "{error}");
    assert!(require_enabled("usage-stats", true).is_ok());
}
