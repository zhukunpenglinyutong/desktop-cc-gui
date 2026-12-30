use super::*;

#[test]
fn permission_auto_answer_selects_first_allow_kind() {
    let params = json!({
        "options": [
            {"kind":"reject_once","optionId":"no"},
            {"kind":"allow_always","optionId":"yes"},
        ]
    });
    let answer = permission_auto_answer(&params).unwrap();
    assert_eq!(answer["outcome"]["optionId"], json!("yes"));
    assert!(permission_auto_answer(&json!({"options":[]})).is_err());
}

#[test]
fn fs_sandbox_rejects_escape() {
    let root = std::env::temp_dir().join(format!("qoder-fs-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let err = confine_path_to_workspace(&root, "/etc/passwd", false).expect_err("escape");
    assert!(err.contains("escapes workspace root"), "{err}");
    let nested = confine_path_to_workspace(&root, "sub/file.txt", true).unwrap();
    assert!(nested.starts_with(std::fs::canonicalize(&root).unwrap()));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn unknown_agent_request_returns_method_not_found() {
    let root = std::env::temp_dir();
        let response = answer_agent_request(&root, &json!(3), "totally/unknown", &json!({}), "");
    assert_eq!(response["error"]["code"], json!(JSONRPC_METHOD_NOT_FOUND));
}

#[test]
fn writes_nested_files_and_preserves_the_content_verbatim() {
    let root = std::env::temp_dir().join(format!("ccgui-acp-path-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let content = "你好👋\nsecond line\n";
    let request = json!({"path":"nested/file.txt","content":content});
    handle_fs_write(&root, &request, "").unwrap();
    assert_eq!(handle_fs_read(&root, &request).unwrap()["content"], content);
    assert!(handle_fs_write(&root, &json!({"path":"nested/file.txt"}), "").is_err());
    assert_eq!(
        std::fs::read_to_string(root.join("nested/file.txt")).unwrap(),
        content
    );
    std::fs::remove_dir_all(root).unwrap();
}
