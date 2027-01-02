use super::config::{mode_id, permission_config_value, resolve_model_value, rpc_code, rpc_error};
use super::*;
use crate::engine::acp_turn::tests::{self as acp_tests, test_core};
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

#[tokio::test]
async fn parked_permission_answers_through_the_registry_context() {
    let (core, registry, emitter) = test_core("minimax");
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
    assert_eq!(parked["questions"][0]["allowOther"], false);
    assert_eq!(parked["questions"][0]["options"][0]["value"], "allow_once");
    assert_eq!(parked["questions"][0]["options"][0]["label"], "Allow once");
    assert!(parked["questions"][0]["options"][0].get("description").is_none());
    assert_eq!(parked["minimaxAcp"]["kinds"]["allow_once"], "allow_once");
    // Stable optionId match (primary path) and legacy unambiguous label match.
    let frame = answer_frame(
        &parked["minimaxAcp"],
        Some(&json!({"Run rm -rf?": "reject"})),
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
    let legacy_frame = answer_frame(
        &parked["minimaxAcp"],
        Some(&json!({"Run rm -rf?": "Reject"})),
    )
    .unwrap();
    assert_eq!(legacy_frame, frame);
    // Dismissal and any unmatched answer both cancel safely.
    assert_eq!(
        answer_frame(&parked["minimaxAcp"], None).unwrap()["result"],
        json!({ "outcome": { "outcome": "cancelled" } })
    );
    assert_eq!(
        answer_frame(&parked["minimaxAcp"], Some(&json!({"Run rm -rf?": "nuke"}))).unwrap()
            ["result"],
        json!({ "outcome": { "outcome": "cancelled" } })
    );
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

#[tokio::test]
async fn duplicate_permission_labels_route_by_stable_option_id_and_cancel_on_ambiguity() {
    let (core, registry, _emitter) = test_core("minimax");
    let mut state = TurnState::new(None);
    let params = json!({
        "toolCall": { "toolCallId": "call-dup", "title": "Run tool" },
        "options": [
            { "optionId": "allow_once_id", "name": "Allow", "kind": "allow_once" },
            { "optionId": "allow_always_id", "name": "Allow", "kind": "allow_always" },
        ],
    });
    assert!(park_permission_for(&core, &mut state, &json!(11), &params, "Antigravity").is_none());
    let parked = registry
        .get("test-run")
        .unwrap()
        .questions
        .lock()
        .unwrap()
        .get("11")
        .cloned()
        .unwrap();
    let ctx = &parked["minimaxAcp"];
    assert_eq!(parked["questions"][0]["options"][0]["value"], "allow_once_id");
    assert_eq!(parked["questions"][0]["options"][1]["value"], "allow_always_id");

    // Picking the first or second "Allow" resolves to its exact stable optionId.
    assert_eq!(
        answer_frame(ctx, Some(&json!({ "Run tool": "allow_once_id" }))).unwrap()["result"],
        json!({ "outcome": { "outcome": "selected", "optionId": "allow_once_id" } })
    );
    assert_eq!(
        answer_frame(ctx, Some(&json!({ "Run tool": "allow_always_id" }))).unwrap()["result"],
        json!({ "outcome": { "outcome": "selected", "optionId": "allow_always_id" } })
    );
    // Sending only the ambiguous display label "Allow" cannot match uniquely -> cancel.
    assert_eq!(
        answer_frame(ctx, Some(&json!({ "Run tool": "Allow" }))).unwrap()["result"],
        json!({ "outcome": { "outcome": "cancelled" } })
    );

    // Swapped option order still resolves by stable optionId.
    let swapped = json!({
        "toolCall": { "toolCallId": "call-swap", "title": "Run tool" },
        "options": [
            { "optionId": "allow_always_id", "name": "Allow", "kind": "allow_always" },
            { "optionId": "allow_once_id", "name": "Allow", "kind": "allow_once" },
        ],
    });
    assert!(park_permission_for(&core, &mut state, &json!(12), &swapped, "Antigravity").is_none());
    let swapped_ctx = &registry
        .get("test-run")
        .unwrap()
        .questions
        .lock()
        .unwrap()
        .get("12")
        .cloned()
        .unwrap()["minimaxAcp"];
    assert_eq!(
        answer_frame(swapped_ctx, Some(&json!({ "Run tool": "allow_once_id" }))).unwrap()["result"],
        json!({ "outcome": { "outcome": "selected", "optionId": "allow_once_id" } })
    );
    assert_eq!(
        answer_frame(swapped_ctx, Some(&json!({ "Run tool": "allow_always_id" }))).unwrap()
            ["result"],
        json!({ "outcome": { "outcome": "selected", "optionId": "allow_always_id" } })
    );

    // Duplicate optionId cannot uniquely map -> release inline with cancelled
    // instead of rendering a misleading button, and answer_frame also cancels
    // defensively if passed an ambiguous id.
    let dup_id = json!({
        "toolCall": { "toolCallId": "call-dup-id", "title": "Run tool" },
        "options": [
            { "optionId": "same_id", "name": "Allow once", "kind": "allow_once" },
            { "optionId": "same_id", "name": "Allow always", "kind": "allow_always" },
        ],
    });
    let inline_cancel =
        park_permission_for(&core, &mut state, &json!(13), &dup_id, "Antigravity")
            .expect("all-duplicate optionIds must cancel inline without parking");
    assert_eq!(
        inline_cancel["result"],
        json!({ "outcome": { "outcome": "cancelled" } })
    );
    assert_eq!(
        answer_frame(
            &json!({ "rpcId": 13, "optionIds": [], "ambiguousOptionIds": ["same_id"] }),
            Some(&json!({ "Run tool": "same_id" })),
        )
        .unwrap()["result"],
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

#[tokio::test]
async fn failed_tool_completion_keeps_the_failure_flag_on_raw_output() {
    acp_tests::check_failed_tool_completion("minimax").await;
}

#[tokio::test]
async fn failed_resume_keeps_a_different_runs_questions() {
    acp_tests::check_failed_resume("minimax").await;
}
