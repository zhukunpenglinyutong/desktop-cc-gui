use super::*;

#[test]
fn detects_oauth_prompt_lines() {
    assert!(is_oauth_prompt(
        "Authentication required for MCP Server: 'crowncad_mcp.' \
             Opening authentication page in your browser. Do you want to continue? [Y/n]: "
    ));
    assert!(is_oauth_prompt(
        r#"Do you want to continue? [Y/n]: {"jsonrpc":"2.0","id":1}"#
    ));
    assert!(!is_oauth_prompt(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
}

#[test]
fn session_progress_is_limited_to_the_prompt_session() {
    let progress = AcpLine::Notification {
        method: "session/update".into(),
        params: json!({
            "sessionId": "s-1",
            "update": {"sessionUpdate": "user_message_chunk"}
        }),
    };
    assert!(is_session_progress(&progress, "s-1"));
    assert!(!is_session_progress(&progress, "s-2"));
    let unrelated = AcpLine::Notification {
        method: "session/update".into(),
        params: json!({
            "sessionId": "s-1",
            "update": {"sessionUpdate": "config_option_update"}
        }),
    };
    assert!(!is_session_progress(&unrelated, "s-1"));
}

#[cfg(unix)]
#[tokio::test]
async fn oauth_prompt_without_progress_ends_with_login_guidance() {
    let mut spawned =
        fake_acp("read request; printf 'Do you want to continue? [Y/n]: '; exec sleep 30");
    spawned.acp.qoder_login = QoderLoginWatch::Watching;
    assert_eq!(
        fake_prompt(&mut spawned).await.unwrap_err(),
        OAUTH_LOGIN_TIMEOUT_MESSAGE
    );
}

#[cfg(unix)]
#[tokio::test]
async fn oauth_prompt_seen_during_session_setup_bounds_the_first_prompt() {
    let session = json!({"jsonrpc": "2.0", "id": 1, "result": {"sessionId": "s-1"}});
    let mut spawned = fake_acp(&format!(
        "read request; printf 'Do you want to continue? [Y/n]: '; echo '{session}'; exec sleep 30"
    ));
    spawned.acp.qoder_login = QoderLoginWatch::Watching;
    let setup = spawned
        .acp
        .request(
            "session/new",
            json!({ "cwd": "/tmp", "mcpServers": [] }),
            SESSION_NEW_TIMEOUT,
            &AtomicBool::new(false),
            None,
            &mut |_| {},
        )
        .await
        .unwrap();
    assert_eq!(setup["sessionId"], "s-1");
    assert_eq!(
        fake_prompt(&mut spawned).await.unwrap_err(),
        OAUTH_LOGIN_TIMEOUT_MESSAGE
    );
}

#[cfg(unix)]
#[tokio::test]
async fn oauth_prompt_after_progress_does_not_end_a_long_turn() {
    let progress = json!({
        "jsonrpc": "2.0", "method": "session/update",
        "params": {
            "sessionId": "s-1",
            "update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "started"}}
        }
    });
    let done = json!({"jsonrpc": "2.0", "id": 1, "result": {"stopReason": "end_turn"}});
    let mut spawned = fake_acp(&format!(
        "read request; printf 'Do you want to continue? [Y/n]: '; echo '{progress}'; \
             echo 'Do you want to continue? [Y/n]'; sleep 0.5; echo '{done}'"
    ));
    spawned.acp.qoder_login = QoderLoginWatch::Watching;
    assert_eq!(
        fake_prompt(&mut spawned).await.unwrap()["stopReason"],
        "end_turn"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn other_acp_engines_ignore_qoder_login_banners() {
    let done = json!({"jsonrpc": "2.0", "id": 1, "result": {"stopReason": "end_turn"}});
    let mut spawned = fake_acp(&format!(
        "read request; echo 'Do you want to continue? [Y/n]'; sleep 0.5; echo '{done}'"
    ));
    assert_eq!(
        fake_prompt(&mut spawned).await.unwrap()["stopReason"],
        "end_turn"
    );
}

#[test]
fn oauth_prompt_quoted_in_protocol_data_is_not_a_login_banner() {
    let mut watch = QoderLoginWatch::Watching;
    watch.observe_stdout(br#"{"text":"Do you want to continue? [Y/n]"}"#);
    assert!(watch == QoderLoginWatch::Watching);
}

#[cfg(unix)]
#[tokio::test]
async fn oauth_prompt_does_not_relabel_an_upstream_timeout() {
    let response = json!({
        "jsonrpc": "2.0", "id": 1,
        "error": {"code": -32603, "message": "upstream connection timed out"}
    });
    let mut spawned = fake_acp(&format!(
        "read request; printf 'Do you want to continue? [Y/n]: '; echo '{response}'"
    ));
    spawned.acp.qoder_login = QoderLoginWatch::Watching;
    let error = fake_prompt(&mut spawned).await.unwrap_err();
    assert!(error.contains("upstream connection timed out"), "{error}");
}
