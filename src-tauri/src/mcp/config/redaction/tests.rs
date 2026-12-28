use super::*;

#[test]
fn redacts_sensitive_url_parts() {
    assert_eq!(
        redact_url("https://user:pass@example.com/mcp?api_key=abc&x=1"),
        "https://***:***@example.com/mcp?api_key=***&x=1"
    );
    assert_eq!(
        redact_url("https://example.com/mcp?token=abc"),
        "https://example.com/mcp?token=***"
    );
    // 无查询串 → 原样。
    assert_eq!(
        redact_url("https://example.com/mcp"),
        "https://example.com/mcp"
    );
    // 非 URL：保守抹掉查询串。
    assert_eq!(redact_url("not a url?token=abc"), "not a url?***");
}

#[test]
fn sensitive_key_detection() {
    for key in [
        "API_KEY",
        "apiKey",
        "access_token",
        "MY_SECRET",
        "auth-token",
        "password",
        "Authorization",
    ] {
        assert!(is_sensitive_key(key), "{key} should be sensitive");
    }
    for key in ["path", "url", "command", "user", "secretary"] {
        assert!(!is_sensitive_key(key), "{key} should not be sensitive");
    }
}
