use super::*;

pub(super) fn sample_req() -> SendRequest {
    SendRequest {
        session_id: None,
        workspace: PathBuf::from("/tmp/ws"),
        prompt: "hello".into(),
        prompt_contributions: Vec::new(),
        native_compact: false,
        images: Vec::new(),
        model: Some("prov/model-a".into()),
        effort: Some("high".into()),
        service_tier: None,
        permission: Some("auto".into()),
        additional_dirs: Vec::new(),
        provider_id: None,
        computer_use: None,
        memory_bot: None,
        allowed_tools: None,
        no_tools: false,
        workspace_extensions: false,
    }
}

#[test]
fn should_use_daemon_gates_only_eligible_local_omp_sends() {
    assert!(should_use_daemon("omp", &sample_req(), false));

    // Bypass and compact both run on the daemon.
    let mut bypass = sample_req();
    bypass.permission = Some("bypass".into());
    bypass.native_compact = true;
    assert!(should_use_daemon("omp", &bypass, false));

    // Plan, WSL, computer_use, memory_bot, non-omp all stay off the daemon.
    assert!(!should_use_daemon("pi", &sample_req(), false));
    assert!(!should_use_daemon("omp", &sample_req(), true));

    let mut plan = sample_req();
    plan.permission = Some("plan".into());
    assert!(!should_use_daemon("omp", &plan, false));

    let mut cu = sample_req();
    cu.computer_use = Some(true);
    assert!(!should_use_daemon("omp", &cu, false));

    let mut mem = sample_req();
    mem.memory_bot = Some("bot-1".into());
    assert!(!should_use_daemon("omp", &mem, false));
}
#[test]
fn resolve_model_value_handles_exact_and_bare_ids() {
    let available = vec![
        "custom-1/gemini-4".to_string(),
        "custom-2/claude-4".to_string(),
    ];
    assert_eq!(
        resolve_model_value("custom-1/gemini-4", &available, None),
        "custom-1/gemini-4"
    );
    assert_eq!(
        resolve_model_value("claude-4", &available, None),
        "custom-2/claude-4"
    );
    assert_eq!(
        resolve_model_value("other/unknown", &available, None),
        "other/unknown"
    );
}

/// Several channels expose the same bare model id; the session's own
/// channel must win, otherwise the first turn lands on a channel that
/// rejects the model (404) and the prompt gets re-sent.
#[test]
fn resolve_model_value_prefers_the_session_channel_for_bare_ids() {
    let available = vec![
        "chan-a/gemini-4-neon".to_string(),
        "chan-b/gemini-4-neon".to_string(),
    ];
    assert_eq!(
        resolve_model_value("gemini-4-neon", &available, Some("chan-b")),
        "chan-b/gemini-4-neon"
    );
    assert_eq!(
        resolve_model_value("gemini-4-neon", &available, Some("missing")),
        "chan-a/gemini-4-neon"
    );
}

#[test]
fn ask_dialog_elicitation_round_trips_single_multi_and_custom_other() {
    let params = json!({
        "mode": "form",
        "sessionId": "s-1",
        "message": "Answer 2 questions",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "q0": {
                    "type": "string",
                    "title": "选择数据库",
                    "description": "存储",
                    "oneOf": [
                        { "const": "SQLite", "title": "SQLite", "description": "单文件" },
                        { "const": "Postgres", "title": "Postgres" }
                    ]
                },
                "q0__other": { "type": "string", "title": "Other (type your own)" },
                "q1": {
                    "type": "array",
                    "title": "启用的特性",
                    "items": {
                        "anyOf": [
                            { "const": "Cache", "title": "Cache" },
                            { "const": "Metrics", "title": "Metrics" }
                        ]
                    }
                },
                "q1__other": { "type": "string", "title": "Other (type your own)" }
            }
        }
    });
    let (req_id, input) = elicitation_to_question(&json!(42), &params).expect("question");
    assert_eq!(req_id, "omp-acp-elicit-42");
    assert_eq!(input["questions"].as_array().unwrap().len(), 2);
    assert_eq!(input["questions"][0]["question"], "选择数据库");
    assert_eq!(input["questions"][0]["multiSelect"], false);
    assert_eq!(input["questions"][1]["multiSelect"], true);

    let parked = &input["ompAcpElicitation"];
    // Custom answer for q0 routes to q0__other; mixed known + custom for q1 splits cleanly.
    let frame = answer_frame(
        parked,
        Some(&json!({
            "选择数据库": "DuckDB",
            "启用的特性": ["Cache", "Tracing"]
        })),
    )
    .unwrap();
    assert_eq!(frame["id"], json!(42));
    assert_eq!(frame["result"]["action"], json!("accept"));
    assert_eq!(frame["result"]["content"]["q0__other"], json!("DuckDB"));
    assert!(frame["result"]["content"].get("q0").is_none());
    assert_eq!(frame["result"]["content"]["q1"], json!(["Cache"]));
    assert_eq!(frame["result"]["content"]["q1__other"], json!("Tracing"));

    // Dismiss -> cancel.
    let dismissed = answer_frame(parked, None).unwrap();
    assert_eq!(dismissed["result"]["action"], json!("cancel"));
}

#[test]
fn confirm_select_and_input_elicitations_map_to_value_field() {
    let confirm = json!({
        "mode": "form",
        "message": "继续执行吗？",
        "requestedSchema": {
            "type": "object",
            "properties": { "value": { "type": "boolean" } },
            "required": ["value"]
        }
    });
    let (_, input) = elicitation_to_question(&json!("c1"), &confirm).unwrap();
    let yes = answer_frame(
        &input["ompAcpElicitation"],
        Some(&json!({ "继续执行吗？": CONFIRM_YES_LABEL })),
    )
    .unwrap();
    assert_eq!(yes["result"]["content"]["value"], json!(true));
    let no = answer_frame(
        &input["ompAcpElicitation"],
        Some(&json!({ "继续执行吗？": "取消" })),
    )
    .unwrap();
    assert_eq!(no["result"]["content"]["value"], json!(false));

    let select = json!({
        "mode": "form",
        "message": "选一个",
        "requestedSchema": {
            "type": "object",
            "properties": { "value": { "type": "string", "enum": ["A", "B"] } },
            "required": ["value"]
        }
    });
    let (_, input) = elicitation_to_question(&json!(7), &select).unwrap();
    let picked =
        answer_frame(&input["ompAcpElicitation"], Some(&json!({ "选一个": "B" }))).unwrap();
    assert_eq!(picked["result"]["content"]["value"], json!("B"));
}

#[test]
fn daemon_spec_captures_auto_approve_and_extra_env() {
    let mut req = sample_req();
    let mut cmd = command_for_binary("omp");
    cmd.env("CUSTOM_API_KEY", "secret");
    cmd.env("CCGUI_SERVED_MODEL_FILE", "/tmp/ignored.tsv");

    let spec_a = OmpDaemonSpec::from_launch("omp".into(), &req, &cmd, None).unwrap();
    assert!(!spec_a.auto_approve);
    assert_eq!(
        spec_a.extra_env.get("CUSTOM_API_KEY").map(String::as_str),
        Some("secret")
    );
    assert!(!spec_a.extra_env.contains_key("CCGUI_SERVED_MODEL_FILE"));

    req.permission = Some("bypass".into());
    let spec_b = OmpDaemonSpec::from_launch("omp".into(), &req, &cmd, None).unwrap();
    assert!(spec_b.auto_approve);
    assert_ne!(spec_a, spec_b);
}

#[test]
fn permission_ask_becomes_a_card_the_user_answers() {
    let params = json!({
        "sessionId": "s1",
        "toolCall": { "toolCallId": "call-1", "title": "rm -rf build" },
        "options": [
            { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
            { "optionId": "allow_always", "name": "Always allow", "kind": "allow_always" },
            { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" },
        ],
    });
    let (request_id, input, tool_use_id) =
        permission_to_question(&json!(11), &params, 3).expect("card");
    assert_eq!(request_id, "omp-acp-perm-3-11");
    assert_eq!(tool_use_id.as_deref(), Some("call-1"));
    assert_eq!(input["questions"][0]["question"], "rm -rf build");
    assert_eq!(
        input["questions"][0]["options"].as_array().map(Vec::len),
        Some(3)
    );
    assert!(input["questions"][0]["options"][0]
        .get("description")
        .is_none());
    let parked = &input["ompAcpPermission"];
    assert_eq!(parked["daemonId"], json!(3));
    assert_eq!(parked["kinds"]["Allow once"], json!("allow_once"));
    assert_eq!(parked["kinds"]["Reject"], json!("reject_once"));
    // Missing title stays empty for frontend i18n fallback.
    let untitled = json!({
        "sessionId": "s1",
        "options": [{ "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" }],
    });
    let (_, untitled_input, _) =
        permission_to_question(&json!(13), &untitled, 3).expect("untitled card");
    assert_eq!(untitled_input["questions"][0]["question"], "");
    // The host never picks: the reply is exactly the option the user chose.
    let frame =
        permission_answer_frame(parked, Some(&json!({ "rm -rf build": "Reject" }))).unwrap();
    assert_eq!(frame["id"], json!(11));
    assert_eq!(
        frame["result"],
        json!({ "outcome": { "outcome": "selected", "optionId": "reject_once" } })
    );
    // Dismissing the card cancels; an unknown label keeps it answerable.
    assert_eq!(
        permission_answer_frame(parked, None).unwrap()["result"],
        json!({ "outcome": { "outcome": "cancelled" } })
    );
    assert!(permission_answer_frame(parked, Some(&json!({ "rm -rf build": "nuke" }))).is_err());
    // An ask with nothing to choose releases OMP inline instead of parking.
    let inline = permission_to_question(&json!(12), &json!({ "options": [] }), 3).unwrap_err();
    assert_eq!(
        inline["result"],
        json!({ "outcome": { "outcome": "cancelled" } })
    );
}

#[test]
fn parse_omp_mcp_servers_translates_stdio_http_sse_and_skips_disabled() {
    let doc = json!({
        "disabledServers": ["blocked"],
        "mcpServers": {
            "codegraph": {
                "type": "stdio",
                "command": "node",
                "args": ["serve", "--mcp"],
                "env": { "LOG": "info" }
            },
            "remote": {
                "type": "http",
                "url": "https://example.test/mcp",
                "headers": { "Authorization": "Bearer x" }
            },
            "stream": {
                "type": "sse",
                "url": "https://example.test/sse"
            },
            "off_flag": {
                "command": "node",
                "enabled": false
            },
            "blocked": {
                "command": "node"
            }
        }
    });
    let servers = parse_omp_mcp_servers(&doc);
    assert_eq!(servers.len(), 3);
    let cg = servers.iter().find(|s| s["name"] == "codegraph").unwrap();
    assert_eq!(cg["command"], "node");
    assert_eq!(cg["args"], json!(["serve", "--mcp"]));
    assert_eq!(cg["env"], json!([{ "name": "LOG", "value": "info" }]));
    let remote = servers.iter().find(|s| s["name"] == "remote").unwrap();
    assert_eq!(remote["type"], "http");
    assert_eq!(remote["url"], "https://example.test/mcp");
    assert_eq!(
        remote["headers"],
        json!([{ "name": "Authorization", "value": "Bearer x" }])
    );
    let stream = servers.iter().find(|s| s["name"] == "stream").unwrap();
    assert_eq!(stream["type"], "sse");
}

#[test]
fn parse_omp_mcp_servers_wraps_on_demand_stdio_entries_through_lazy_proxy() {
    let doc = json!({
        "mcpServers": {
            "codegraph": {
                "type": "stdio",
                "command": "node",
                "args": ["serve", "--mcp"]
            },
            "eager": {
                "type": "stdio",
                "command": "python",
                "args": ["srv.py"]
            }
        }
    });
    let on_demand: std::collections::HashSet<String> = ["codegraph".to_string()].into();
    let servers = parse_omp_mcp_servers_with_lazy(&doc, &on_demand, |cmd, args| {
        let mut wrapped = vec!["--mcp-lazy".to_string(), "--".to_string(), cmd.to_string()];
        wrapped.extend(args.iter().cloned());
        Ok(("ccgui-next".to_string(), wrapped))
    });
    let cg = servers.iter().find(|s| s["name"] == "codegraph").unwrap();
    assert_eq!(cg["command"], "ccgui-next");
    assert_eq!(
        cg["args"],
        json!(["--mcp-lazy", "--", "node", "serve", "--mcp"])
    );
    let eager = servers.iter().find(|s| s["name"] == "eager").unwrap();
    assert_eq!(eager["command"], "python");
    assert_eq!(eager["args"], json!(["srv.py"]));
}

#[test]
fn numeric_and_free_text_asks_keep_types_and_omit_missing_answers() {
    let params = json!({
        "mode":"form",
        "requestedSchema":{"properties":{
            "q10":{"type":"string","title":"留言"},
            "q2":{"type":"number","title":"比例"},
            "q1":{"type":"integer","title":"份数"},
            "q3":{"type":"string","title":"跳过"}
        }}
    });
    let (_, input) = elicitation_to_question(&json!("typed"), &params).unwrap();
    let context = &input["ompAcpElicitation"];
    let keys = context["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field["key"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(keys, ["q1", "q2", "q3", "q10"]);
    let reply = answer_frame(
        context,
        Some(&json!({"份数":"4","比例":"0.25","留言":"试试🦀"})),
    )
    .unwrap();
    assert_eq!(reply["id"], "typed");
    assert_eq!(
        reply["result"],
        json!({
            "action":"accept",
            "content":{"q1":4,"q2":0.25,"q10":"试试🦀"}
        })
    );
    let cancelled = answer_frame(context, None).unwrap();
    assert_eq!(cancelled["result"], json!({"action":"cancel"}));
}
