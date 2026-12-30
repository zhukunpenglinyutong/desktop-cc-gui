use super::*;

#[test]
fn comments_and_trailing_commas_never_change_string_contents() {
    let raw = r#"{
        "command":"token,]",
        "url":"https://localhost/path/*literal*/", // real comment
        "args":["a,}", "quote\"//literal", "中文🙂", /* remove */ ],
    }"#;
    let result = parse_jsonc(raw, "fixture").unwrap();
    assert_eq!(result["command"], "token,]");
    assert_eq!(result["url"], "https://localhost/path/*literal*/");
    assert_eq!(
        result["args"],
        serde_json::json!(["a,}", "quote\"//literal", "中文🙂"])
    );
    assert!(strip_jsonc(r#"{"command":"unterminated\"#).is_none());
}
