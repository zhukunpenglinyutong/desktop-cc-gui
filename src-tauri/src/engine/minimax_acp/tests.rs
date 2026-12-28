use super::config::{mode_id, permission_config_value, resolve_model_value, rpc_code, rpc_error};
use super::*;

#[test]
fn session_id_survives_both_handshake_shapes() {
    assert_eq!(
        extract_session_id(&json!({ "sessionId": "mvs_a", "modes": {} })),
        Some("mvs_a".to_string())
    );
    assert_eq!(
        extract_session_id(&json!({ "_meta": { "sessionId": "mvs_b" } })),
        Some("mvs_b".to_string())
    );
    assert_eq!(extract_session_id(&json!({ "session_id": " " })), None);
}

fn modes_result(modes: Value) -> Value {
    json!({ "sessionId": "mvs_a", "modes": { "availableModes": modes } })
}

/// The live session/new shape (mcode 0.5.1): only `default` and `plan`
/// are session modes — everything else lives in the `permissionMode`
/// config option, so only the plan request routes through `mode_id`.
#[test]
fn mode_matching_reads_advertised_ids_and_names() {
    let modes = json!([
        { "id": "default", "name": "Default" },
        { "id": "plan", "name": "Plan" },
    ]);
    assert_eq!(
        mode_id(Some("plan"), &modes_result(modes.clone())).as_deref(),
        Some("plan")
    );
    // Non-plan permissions never match a session mode: they ride the
    // `permissionMode` config option instead.
    assert_eq!(mode_id(Some("auto"), &modes_result(modes.clone())), None);
    assert_eq!(mode_id(Some("bypass"), &modes_result(modes)), None);
    // Flat string-mode spellings also match.
    let flat = json!(["default", "plan"]);
    assert_eq!(
        mode_id(Some("plan"), &modes_result(flat)).as_deref(),
        Some("plan")
    );
    // No advertised modes → None (the driver keeps the CLI default).
    assert_eq!(mode_id(Some("plan"), &json!({})), None);
}

#[test]
fn permission_config_maps_onto_the_verified_values() {
    assert_eq!(permission_config_value("auto"), "auto");
    assert_eq!(permission_config_value("manual"), "default");
    assert_eq!(permission_config_value("bypass"), "bypassPermissions");
    assert_eq!(permission_config_value("plan"), "auto");
}

/// The live `model` config option (mcode 0.5.1): internal
/// `m:<provider>:<model>:v:<variant>` values only.
fn model_session_result() -> Value {
    json!({
        "sessionId": "mvs_a",
        "configOptions": [
            { "id": "permissionMode", "options": [
                { "value": "default", "name": "Ask" },
                { "value": "auto", "name": "Auto" },
                { "value": "bypassPermissions", "name": "Full access" },
            ]},
            { "id": "model", "options": [
                { "value": "m:minimax:MiniMax-M3:v:", "name": "MiniMax-M3" },
                { "value": "m:minimax:MiniMax-M3:v:thinking", "name": "MiniMax-M3 · thinking" },
                { "value": "m:minimax:MiniMax-M2.7-highspeed:v:thinking", "name": "MiniMax-M2.7-highspeed · thinking" },
                { "value": "m:minimax:MiniMax-M2.7:v:thinking", "name": "MiniMax-M2.7 · thinking" },
            ]},
        ],
    })
}

#[test]
fn model_resolution_matches_live_config_values() {
    // Thinking variant preferred for a normal effort request…
    assert_eq!(
        resolve_model_value(
            &model_session_result(),
            "minimax/MiniMax-M3",
            Some("medium")
        )
        .as_deref(),
        Some("m:minimax:MiniMax-M3:v:thinking")
    );
    // …plain variant when the effort is off, with a fall-back to the
    // first candidate when the wanted variant does not exist.
    assert_eq!(
        resolve_model_value(&model_session_result(), "minimax/MiniMax-M3", Some("off")).as_deref(),
        Some("m:minimax:MiniMax-M3:v:")
    );
    assert_eq!(
        resolve_model_value(
            &model_session_result(),
            "minimax/MiniMax-M2.7-highspeed",
            Some("high")
        )
        .as_deref(),
        Some("m:minimax:MiniMax-M2.7-highspeed:v:thinking")
    );
    // A `#variant` suffix on the picker id is stripped before matching.
    assert_eq!(
        resolve_model_value(
            &model_session_result(),
            "minimax/MiniMax-M2.7#thinking",
            None
        )
        .as_deref(),
        Some("m:minimax:MiniMax-M2.7:v:thinking")
    );
    // Unknown model / no model option at all → None (keep CLI default).
    assert_eq!(
        resolve_model_value(&model_session_result(), "minimax/Nope-M99", None),
        None
    );
    assert_eq!(
        resolve_model_value(&json!({}), "minimax/MiniMax-M3", None),
        None
    );
}

#[test]
fn parse_model_option_skips_non_conforming_values() {
    assert_eq!(
        parse_model_option_value("m:minimax:MiniMax-M3:v:"),
        Some(("minimax/MiniMax-M3".to_string(), String::new()))
    );
    assert_eq!(
        parse_model_option_value("m:minimax:MiniMax-M2.7:v:thinking"),
        Some(("minimax/MiniMax-M2.7".to_string(), "thinking".to_string()))
    );
    assert_eq!(parse_model_option_value("minimax/MiniMax-M3"), None);
    assert_eq!(parse_model_option_value("m:::v:"), None);
}

/// The live session/new menu (mcode 0.5.1): variant entries collapse to
/// one row per model, labels lose their variant suffix, and the CLI's
/// configured default leads — including providers the user added
/// themselves (a GLM channel lists as glm/…).
#[test]
fn probe_menu_collapses_variants_and_leads_with_the_default() {
    let rows = models_from_config_options(&json!({
        "sessionId": "mvs_a",
        "configOptions": [
            { "id": "permissionMode", "options": [] },
            { "id": "model", "currentValue": "m:minimax:MiniMax-M2.7:v:thinking", "options": [
                { "value": "m:minimax:MiniMax-M3:v:", "name": "MiniMax-M3" },
                { "value": "m:minimax:MiniMax-M3:v:thinking", "name": "MiniMax-M3 · thinking" },
                { "value": "m:glm:glm-4.7:v:thinking", "name": "glm-4.7 · thinking" },
                { "value": "m:minimax:MiniMax-M2.7:v:thinking", "name": "MiniMax-M2.7 · thinking" },
            ]},
        ],
    }));
    assert_eq!(
        rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        ["minimax/MiniMax-M2.7", "minimax/MiniMax-M3", "glm/glm-4.7"]
    );
    assert!(rows[0].is_default);
    assert!(!rows[1].is_default);
    assert_eq!(rows[1].name.as_deref(), Some("MiniMax-M3"));
    assert_eq!(rows[2].name.as_deref(), Some("glm-4.7"));
    // A handshake without a model option yields an empty menu.
    assert!(models_from_config_options(&json!({ "configOptions": [] })).is_empty());
}

fn permission_params() -> Value {
    json!({
        "sessionId": "mvs_a",
        "toolCall": { "toolCallId": "call-1", "title": "Run rm -rf?", "kind": "execute" },
        "options": [
            { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
            { "optionId": "reject", "name": "Reject", "kind": "reject_once" },
        ],
    })
}

/// Keeps the raw event JSON: parking is only observable through what the
/// frontend receives and what the registry holds for the answer.
struct CollectingEmitter(std::sync::Mutex<Vec<String>>);

impl crate::event_sink::Emit for CollectingEmitter {
    fn emit_json(&self, _name: &str, raw_json: &str) {
        self.0.lock().unwrap().push(raw_json.to_string());
    }
}

fn test_core() -> (
    TurnCore,
    Arc<crate::engine::ProcessRegistry>,
    Arc<CollectingEmitter>,
) {
    use crate::engine::registry::ChildEntry;
    use crate::event_sink::EventSink;
    let emitter = Arc::new(CollectingEmitter(std::sync::Mutex::new(Vec::new())));
    let registry = Arc::new(crate::engine::ProcessRegistry::default());
    registry.insert(
        "test-run".to_string(),
        ChildEntry {
            child: None,
            pid: 4_000_000_421,
            run_id: "test-run".to_string(),
            killed: Arc::new(AtomicBool::new(false)),
            reader_abort: Arc::new(std::sync::OnceLock::new()),
            stdin: None,
            questions: Arc::new(Mutex::new(HashMap::new())),
            plans: Arc::new(Mutex::new(HashMap::new())),
        },
    );
    let core = TurnCore {
        sink: EventSink::new(emitter.clone()),
        registry: Arc::clone(&registry),
        engine_id: "minimax".to_string(),
        run_id: "test-run".to_string(),
        db: None,
        followup: None,
    };
    (core, registry, emitter)
}

#[tokio::test]
async fn parked_permission_answers_through_the_registry_context() {
    let (core, registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    assert!(park_permission(&core, &mut state, &json!(7), &permission_params()).is_none());
    let parked = registry
        .get("test-run")
        .unwrap()
        .questions
        .lock()
        .unwrap()
        .get("7")
        .cloned()
        .expect("the permission ask stays parked until the user answers");
    assert_eq!(parked["questions"][0]["question"], "Run rm -rf?");
    assert_eq!(parked["questions"][0]["options"][0]["label"], "Allow once");
    // The card payload the frontend renders, plus the context the answer
    // command reads (`input.get("minimaxAcp")`).
    let frame = answer_frame(
        &parked["minimaxAcp"],
        Some(&json!({"Run rm -rf?": "Reject"})),
    )
    .unwrap();
    assert_eq!(
        frame,
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "result": { "outcome": { "outcome": "selected", "optionId": "reject" } },
        })
    );
    // Dismissal cancels; an unknown label keeps the card answerable.
    assert_eq!(
        answer_frame(&parked["minimaxAcp"], None).unwrap()["result"],
        json!({ "outcome": { "outcome": "cancelled" } })
    );
    assert!(answer_frame(&parked["minimaxAcp"], Some(&json!({"Run rm -rf?": "nuke"}))).is_err());
    core.sink.flush();
    assert!(emitter.0.lock().unwrap().join(" ").contains("minimaxAcp"));
    // An ask with no answerable options releases the CLI inline.
    assert!(park_permission(&core, &mut state, &json!(8), &json!({ "options": [] })).is_some());
    // A malformed ask (no options at all) must release inline too — a
    // `None` would leave the CLI parked with nothing parked to answer it.
    let release = park_permission(&core, &mut state, &json!(9), &json!({ "sessionId": "s" }));
    assert!(release.is_some());
    assert_eq!(
        release.unwrap()["result"],
        json!({ "outcome": { "outcome": "cancelled" } })
    );
}

#[test]
fn rpc_error_recovery_keeps_code_and_message() {
    let raw = "rpc:session/set_config_option:-32601:Method not found";
    let error = rpc_error(raw, "session/set_config_option");
    assert_eq!(error.code, -32601);
    assert_eq!(error.message, "Method not found");
    assert_eq!(rpc_code(raw), Some(-32601));
    assert_eq!(rpc_code("rpc timed out"), None);
}

#[test]
fn usage_and_updates_project_onto_frontend_keys() {
    let usage =
        prompt_usage(&json!({ "_meta": { "inputTokens": 10, "outputTokens": 5 } })).unwrap();
    assert_eq!(usage["totalTokens"], json!(15));
    assert_eq!(
        usage_update(
            &json!({"update": {"sessionUpdate": "usage_update", "used": 100, "size": 200000}})
        )
        .unwrap()["model_context_window"],
        json!(200000)
    );
    assert!(usage_update(&json!({"update": {"sessionUpdate": "agent_message_chunk"}})).is_none());
    assert!(prompt_usage(&json!({})).is_none());
}

fn assert_edit_results(emitter: &CollectingEmitter) {
    let events: Vec<Value> = emitter
        .0
        .lock()
        .unwrap()
        .iter()
        .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).expect("event json"))
        .filter(|event| event["kind"] == "message")
        .map(|event| event["data"].clone())
        .collect();
    let ids: Vec<_> = events
        .iter()
        .map(|event| event["toolCallId"].as_str())
        .collect();
    assert_eq!(
        ids,
        ["call-1", "call-ok", "call-2", "call-1", "call-2", "call-ok"].map(Some)
    );
    let results: Vec<_> = events
        .iter()
        .filter_map(|event| event.get("result"))
        .collect();
    assert_eq!(
        results.len(),
        3,
        "expected 3 tool result events: {results:?}"
    );
    assert_eq!(results[0]["isError"], json!(true));
    assert_eq!(results[0]["details"]["isError"], json!(true));
    assert_eq!(results[1], &json!({ "isError": true }));
    assert!(results[2].get("isError").is_none());
    assert_eq!(results[2]["details"]["path"], json!("ok.md"));
}

#[tokio::test]
async fn failed_tool_completion_keeps_the_failure_flag_on_raw_output() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();

    // Start all three edits before any of the same-name receipts arrives.
    for id in ["call-1", "call-ok", "call-2"] {
        handle_session_update(
            &core,
            &mut state,
            &mut view,
            &json!({
                "update": { "sessionUpdate": "tool_call", "toolCallId": id,
                    "name": "edit", "status": "pending", "rawInput": { "path": id } }
            }),
        );
    }
    // 1. failed 带 rawOutput（含 details.isError）。
    handle_session_update(
        &core,
        &mut state,
        &mut view,
        &json!({
            "sessionId": "s-acp",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "name": "edit",
                "status": "failed",
                "content": [{ "type": "content", "content": { "type": "text", "text": "Validation failed" } }],
                "rawOutput": {
                    "content": [{ "type": "text", "text": "Validation failed" }],
                    "details": { "isError": true, "error": "Validation failed" }
                }
            }
        }),
    );
    // 2. 仅 status=failed（无文本、无 rawOutput）。
    handle_session_update(
        &core,
        &mut state,
        &mut view,
        &json!({
            "sessionId": "s-acp",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-2",
                "name": "edit",
                "status": "failed"
            }
        }),
    );
    // 3. 成功对照：正常完成不打失败标记。
    handle_session_update(
        &core,
        &mut state,
        &mut view,
        &json!({
            "sessionId": "s-acp",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-ok",
                "name": "edit",
                "status": "completed",
                "rawOutput": { "details": { "path": "ok.md" } }
            }
        }),
    );
    core.sink.flush();
    assert_edit_results(&emitter);
}

#[tokio::test]
async fn failed_resume_keeps_a_different_runs_questions() {
    let (core, registry, emitter) = test_core();
    let own = registry.get(&core.run_id).unwrap();
    let mut other = test_core().1.get("test-run").unwrap();
    other.run_id = "other-run".into();
    other.pid += 1;
    other
        .questions
        .lock()
        .unwrap()
        .insert("other-question".into(), json!({}));
    other
        .plans
        .lock()
        .unwrap()
        .insert("other-plan".into(), json!({"revision":1}));
    registry.insert_alias("resumed".into(), other.clone());
    own.questions
        .lock()
        .unwrap()
        .insert("own-question".into(), json!({}));
    let req = SendRequest {
        session_id: Some("resumed".into()),
        workspace: std::env::temp_dir(),
        prompt: "测试提问".to_string(),
        prompt_contributions: Vec::new(),
        native_compact: false,
        images: Vec::new(),
        model: None,
        effort: None,
        service_tier: None,
        permission: None,
        additional_dirs: Vec::new(),
        provider_id: None,
        computer_use: None,
        memory_bot: None,
        allowed_tools: None,
        no_tools: false,
        workspace_extensions: false,
    };

    // A path under a non-existent directory forces spawn failure without
    // executing an installed engine or consulting the user's configuration.
    let missing = req
        .workspace
        .join(uuid::Uuid::new_v4().to_string())
        .join("missing-cli");
    let built = BuiltCommand {
        command: tokio::process::Command::new(missing),
        keep_stdin_open: true,
        stdin_payload: None,
        cleanup_files: Vec::new(),
        mcp_restore: None,
        preassigned_session_id: req.session_id.clone(),
    };
    run_acp_turn(core, req, built, own.killed, own.pid).await;
    assert!(own.questions.lock().unwrap().is_empty());
    assert!(registry.get("test-run").is_none());
    assert_eq!(registry.get("resumed").unwrap().run_id, "other-run");
    assert!(other
        .questions
        .lock()
        .unwrap()
        .contains_key("other-question"));
    assert!(other.plans.lock().unwrap().contains_key("other-plan"));
    let emitted = emitter.0.lock().unwrap().join(" ");
    assert!(emitted.contains("own-question") && emitted.contains("failed to spawn"));
    assert!(!emitted.contains("other-question"));
}
