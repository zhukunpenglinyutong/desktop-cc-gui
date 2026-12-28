use super::*;

#[test]
fn parses_response_notification_and_agent_request() {
    let response = json!({"jsonrpc":"2.0","id":1,"result":{"ok":true}});
    match parse_acp_line(response) {
        AcpLine::Response { id, result, error } => {
            assert_eq!(id, json!(1));
            assert_eq!(result, Some(json!({"ok":true})));
            assert!(error.is_none());
        }
        _ => panic!("expected response"),
    }
    let notification = json!({
        "jsonrpc":"2.0",
        "method":"session/update",
        "params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}}
    });
    match parse_acp_line(notification) {
        AcpLine::Notification { method, .. } => assert_eq!(method, "session/update"),
        _ => panic!("expected notification"),
    }
    // method + id = the agent is asking US (permission, fs).
    let request = json!({"jsonrpc":"2.0","id":9,"method":"session/request_permission","params":{}});
    match parse_acp_line(request) {
        AcpLine::AgentRequest { id, method, .. } => {
            assert_eq!(id, json!(9));
            assert_eq!(method, "session/request_permission");
        }
        _ => panic!("expected agent request"),
    }
    // String ids key responses too.
    assert_eq!(jsonrpc_id_key(&json!("req-1")).as_deref(), Some("req-1"));
    assert_eq!(jsonrpc_id_key(&json!(7)).as_deref(), Some("7"));
    assert!(matches!(
        parse_acp_line(json!({"hello":"world"})),
        AcpLine::Other
    ));
    assert!(matches!(
        parse_acp_line(json!({"jsonrpc":"2.0"})),
        AcpLine::Other
    ));
    let error = json!({"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"no such method"}});
    match parse_acp_line(error) {
        AcpLine::Response {
            error: Some(error), ..
        } => {
            assert_eq!(error.code, -32601);
            assert_eq!(error.message, "no such method");
        }
        _ => panic!("expected error response"),
    }
}

#[test]
fn rpc_error_message_strips_the_code_prefix() {
    assert_eq!(parse_rpc_error_message("rpc:-32601:no method"), "no method");
    assert_eq!(parse_rpc_error_message("plain failure"), "plain failure");
}

#[test]
fn rpc_internal_error_retains_safe_details_instead_of_hiding_the_cause() {
    let response = json!({"jsonrpc":"2.0", "id":4, "error": {
        "code":-32603, "message":"Internal error", "data": {
            "details":"Unknown model alias: missing-model; api_key=sk-private\nprivate stack trace",
            "request": {"prompt":"private conversation"}
        }
    }});
    let AcpLine::Response {
        error: Some(error), ..
    } = parse_acp_line(response)
    else {
        panic!("expected RPC error");
    };
    assert!(error.message.contains("Unknown model alias: missing-model"));
    assert!(!error.message.contains("sk-private"));
    assert!(!error.message.contains("private stack"));
    assert!(!error.message.contains("private conversation"));
}

#[test]
fn qoder_keeps_held_errors_and_non_rpc_diagnostics_ahead_of_stderr() {
    let err = Arc::new(Mutex::new("fatal".into()));
    let mut view = TurnView::default();
    assert_eq!(terminal_message("plain".into(), &view, &err), "plain");
    assert_eq!(
        terminal_message("rpc:1: value ".into(), &view, &err),
        " value "
    );
    view.pending_error_chunks.push("[Error] held".into());
    assert_eq!(
        terminal_message("rpc:1:bad".into(), &view, &err),
        "[Error] held"
    );
}

#[test]
fn framing_distinguishes_null_and_missing_values() {
    for value in [
        Value::Null,
        json!(12),
        json!({"id":null}),
        json!({"method":4}),
    ] {
        assert!(matches!(parse_acp_line(value), AcpLine::Other));
    }
    let reply = parse_acp_line(json!({"id":0,"method":null,"result":null}));
    assert!(matches!(
        reply,
        AcpLine::Response {
            result: Some(Value::Null),
            ..
        }
    ));
    let notice = parse_acp_line(json!({"id":null,"method":"session/update"}));
    assert!(matches!(
        notice,
        AcpLine::Notification {
            params: Value::Null,
            ..
        }
    ));
}
