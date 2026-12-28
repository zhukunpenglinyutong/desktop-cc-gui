use super::*;

use super::super::sidecar::{parse_served_model_sidecar, sweep_stale_served_models};
use super::super::stream::parse_pi_family_line_with_sidecar;
#[test]
fn sidecar_returns_the_newest_matching_provider_model() {
    let text = "gen-1\ta/model-old\ngen-2\tb/model\ngen-1\ta/model-new\n";
    assert_eq!(
        parse_served_model_sidecar(text, "gen-1").as_deref(),
        Some("a/model-new")
    );
    assert_eq!(
        parse_served_model_sidecar(text, "gen-2").as_deref(),
        Some("b/model")
    );
    assert_eq!(parse_served_model_sidecar(text, "gen-3"), None);
    assert_eq!(parse_served_model_sidecar("malformed-line\n", "x"), None);
}

/// A sidecar under the system temp dir, never the real app home.
fn temp_sidecar(tag: &str, rows: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "ccgui-served-models-{tag}-{}.tsv",
        std::process::id()
    ));
    std::fs::write(&path, rows).unwrap();
    path
}

fn message_end_with_sidecar(
    message: serde_json::Value,
    sidecar: &std::path::Path,
) -> Vec<EngineEvent> {
    let mut out = Vec::new();
    parse_pi_family_line_with_sidecar(
        &serde_json::json!({ "type": "message_end", "message": message }).to_string(),
        &mut out,
        Some(sidecar),
    );
    out
}

fn served_model_of(out: &[EngineEvent]) -> Option<&str> {
    out.iter().find_map(|e| match e {
        EngineEvent::Served {
            model: Some(model), ..
        } => Some(model.as_str()),
        _ => None,
    })
}

#[test]
fn message_end_uses_the_run_sidecar_when_upstream_model_is_absent() {
    let path = temp_sidecar("hit", "gen-sidecar\tdeepseek/deepseek-v4.1-flash-1017\n");
    let out = message_end_with_sidecar(
        serde_json::json!({ "model": "deepseek-v4.1-flash", "responseId": "gen-sidecar" }),
        &path,
    );
    let _ = std::fs::remove_file(&path);
    assert_eq!(
        served_model_of(&out),
        Some("deepseek/deepseek-v4.1-flash-1017"),
        "the provider-reported model must be used as served evidence: {out:?}"
    );
}

#[test]
fn message_end_accepts_snake_case_and_plain_response_ids() {
    // Provider/runtime payloads are not consistent about the field name:
    // the sidecar key is the provider's response id regardless of which
    // spelling the runtime used on the assistant message.
    for field in ["response_id", "id"] {
        let path = temp_sidecar(field, "chatcmpl-1\tserved/model\n");
        let out = message_end_with_sidecar(
            serde_json::json!({ "model": "requested-model", field: "chatcmpl-1" }),
            &path,
        );
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            served_model_of(&out),
            Some("served/model"),
            "message.{field} must key the sidecar lookup: {out:?}"
        );
    }
}

#[test]
fn message_end_without_a_response_id_adopts_no_sidecar_row() {
    // omp's background calls (session title and the like) go through the
    // same observed fetch: a lone row can be one of them, e.g. when the
    // turn's own request failed before any response. A message that does
    // not name its response id — a failed call, a user or tool-result
    // message — therefore adopts nothing.
    let path = temp_sidecar("lone", "gen-title\tvendor/smol-upstream\n");
    let failed = message_end_with_sidecar(
        serde_json::json!({ "role": "assistant", "model": "main-model", "stopReason": "error" }),
        &path,
    );
    let tool_result = message_end_with_sidecar(
        serde_json::json!({ "role": "toolResult", "toolCallId": "call-1" }),
        &path,
    );
    let _ = std::fs::remove_file(&path);
    assert_eq!(served_model_of(&failed), None, "{failed:?}");
    assert_eq!(served_model_of(&tool_result), None, "{tool_result:?}");
}

#[test]
fn message_end_without_a_sidecar_reports_no_served_model() {
    let mut out = Vec::new();
    parse_pi_family_line_with_sidecar(
        &serde_json::json!({
            "type": "message_end",
            "message": { "model": "requested-model", "responseId": "gen-1" }
        })
        .to_string(),
        &mut out,
        None,
    );
    assert_eq!(served_model_of(&out), None, "{out:?}");
}

#[test]
fn only_runs_that_load_the_bridge_get_a_sidecar() {
    let plain = plan_req(None);
    assert!(loads_served_model_bridge("omp", &plain));
    assert!(loads_served_model_bridge("pi", &plain));
    // omp plan requests run over ACP without the extension.
    assert!(!loads_served_model_bridge("omp", &plan_req(Some("plan"))));
    // Read-only pi passes --no-extensions.
    let read_only = SendRequest {
        allowed_tools: Some(vec!["read".to_string()]),
        ..plan_req(None)
    };
    assert!(!loads_served_model_bridge("pi", &read_only));
    assert!(!loads_served_model_bridge("claude", &plain));
}

#[test]
fn reports_served_only_once_a_sidecar_is_attached() {
    let engine = omp();
    assert!(!engine.reports_served(), "no observer, nothing to report");
    engine.set_served_models_file(std::path::Path::new("/tmp/ccgui-served.tsv"));
    assert!(engine.reports_served());
}

#[test]
fn sweep_removes_only_stale_sidecars() {
    let dir =
        std::env::temp_dir().join(format!("ccgui-served-models-sweep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sidecar = dir.join("run-1.tsv");
    let other = dir.join("notes.txt");
    std::fs::write(&sidecar, "gen-1\tmodel\n").unwrap();
    std::fs::write(&other, "keep").unwrap();

    sweep_stale_served_models(&dir, std::time::Duration::from_secs(3600));
    assert!(sidecar.exists(), "a fresh sidecar may belong to a live run");

    sweep_stale_served_models(&dir, std::time::Duration::ZERO);
    let swept = !sidecar.exists();
    let kept = other.exists();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(swept, "a sidecar past the threshold is a leftover");
    assert!(kept, "only .tsv sidecars are swept");
}

#[test]
fn message_end_reports_the_served_model() {
    // `upstreamModel` is the id recovered from the response itself
    // (thinking signature / router) and wins over the runtime's record.
    let mut out = Vec::new();
    parse_pi_family_line(
        &serde_json::json!({
            "type": "message_end",
            "message": {
                "model": "claude-opus-5-5",
                "upstreamModel": "claude-opus-4-1-20250805"
            }
        })
        .to_string(),
        &mut out,
    );
    assert!(
        out.iter().any(|e| matches!(
            e,
            EngineEvent::Served { model: Some(model), effort: None }
                if model == "claude-opus-4-1-20250805"
        )),
        "got {out:?}"
    );

    // No upstream id recovered: `message.model` is the runtime's request
    // record, not evidence of what served the turn. Echoing it here made
    // the response check report the request as its own response.
    let mut out = Vec::new();
    parse_pi_family_line(
        &serde_json::json!({
            "type": "message_end",
            "message": { "model": "kimi-k2" }
        })
        .to_string(),
        &mut out,
    );
    assert!(
        !out.iter()
            .any(|e| matches!(e, EngineEvent::Served { model: Some(_), .. })),
        "the requested id must not be reported as served: {out:?}"
    );

    // Effort is still independent evidence even when the model is unknown.
    let mut out = Vec::new();
    parse_pi_family_line(
        &serde_json::json!({
            "type": "message_end",
            "message": { "model": "kimi-k2", "thinking_effort": "high" }
        })
        .to_string(),
        &mut out,
    );
    assert!(
        out.iter().any(|e| matches!(
            e,
            EngineEvent::Served { model: None, effort: Some(level) } if level == "high"
        )),
        "got {out:?}"
    );
}

#[test]
fn message_end_reports_actual_thinking_effort() {
    let mut out = Vec::new();
    parse_pi_family_line(
        &serde_json::json!({
            "type": "message_end",
            "message": { "model": "kimi-k2", "thinking_effort": "xhigh" }
        })
        .to_string(),
        &mut out,
    );
    assert!(
        out.iter()
            .any(|e| matches!(e, EngineEvent::Effort(level) if level == "xhigh")),
        "got {out:?}"
    );

    // Blank or absent effort emits nothing.
    for line in [
        serde_json::json!({ "type": "message_end", "thinking_effort": " " }).to_string(),
        serde_json::json!({ "type": "message_end", "message": {} }).to_string(),
    ] {
        let mut out = Vec::new();
        parse_pi_family_line(&line, &mut out);
        assert!(
            !out.iter().any(|e| matches!(e, EngineEvent::Effort(_))),
            "got {out:?}"
        );
    }
}
