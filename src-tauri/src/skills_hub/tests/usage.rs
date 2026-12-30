use super::*;

// ===== skill usage =====

fn write_transcript(projects_dir: &Path, project: &str, file: &str, lines: &[String]) {
    let dir = projects_dir.join(project);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(file), format!("{}\n", lines.join("\n"))).unwrap();
}

fn skill_block_line(ts: &str, blocks: &[(&str, &str)], usage: &str) -> String {
    let content: Vec<String> = blocks
        .iter()
        .map(|(id, skill)| {
            format!(
                r#"{{"type":"tool_use","name":"Skill","id":"{id}","input":{{"skill":"{skill}"}}}}"#
            )
        })
        .collect();
    format!(
        r#"{{"timestamp":"{ts}","message":{{"model":"m","usage":{usage},"content":[{}]}}}}"#,
        content.join(",")
    )
}

#[test]
fn usage_scan_dedup_share_and_last_used() {
    let home = TestDir::new("usage-home");
    let store = TestDir::new("usage-skills");
    let _env = EnvGuard::new(&[("CCGUI_SKILLS_HUB_HOME", store.path())]);
    let projects = home.path().join(".claude").join("projects");

    let line_b1 = skill_block_line(
        "2026-01-02T00:00:00.000Z",
        &[("b1", "pdf")],
        r#"{"input_tokens":100,"output_tokens":50,"cache_read_input_tokens":20,"cache_creation_input_tokens":10}"#,
    );
    write_transcript(&projects, "p1", "a.jsonl", std::slice::from_ref(&line_b1));
    write_transcript(
        &projects,
        "p1",
        "b.jsonl",
        &[
            line_b1,
            skill_block_line(
                "2026-01-01T00:00:00.000Z",
                &[("b2", "pdf"), ("b3", "xlsx")],
                r#"{"input_tokens":90,"output_tokens":30}"#,
            ),
            r#"{"message":{"content":[{"type":"tool_use","name":"Other"}]}}"#.to_string(),
            r#"{"name":"Skill" broken"#.to_string(),
        ],
    );

    let result = scan_skill_usage_in(&projects, false);
    assert_eq!(result.get("scannedFiles").and_then(Value::as_i64), Some(2));
    assert_eq!(
        result.get("totalInvocations").and_then(Value::as_i64),
        Some(3)
    );
    assert_eq!(result.get("cached").and_then(Value::as_bool), Some(false));
    let skills = result.get("skills").and_then(Value::as_array).unwrap();
    assert_eq!(skills.len(), 2);
    let pdf = &skills[0];
    assert_eq!(pdf.get("skill").and_then(Value::as_str), Some("pdf"));
    assert_eq!(pdf.get("invocations").and_then(Value::as_i64), Some(2));
    assert_eq!(
        pdf.get("lastUsedAt").and_then(Value::as_str),
        Some("2026-01-02T00:00:00.000Z")
    );
    let pdf_tokens = pdf.get("tokens").unwrap();
    assert_eq!(
        pdf_tokens.get("input_tokens").and_then(Value::as_i64),
        Some(145)
    );
    assert_eq!(
        pdf_tokens.get("output_tokens").and_then(Value::as_i64),
        Some(65)
    );
    assert_eq!(
        pdf_tokens.get("total_tokens").and_then(Value::as_i64),
        Some(240)
    );
    let xlsx = &skills[1];
    assert_eq!(xlsx.get("invocations").and_then(Value::as_i64), Some(1));
    assert_eq!(
        xlsx.get("tokens")
            .unwrap()
            .get("total_tokens")
            .and_then(Value::as_i64),
        Some(60)
    );

    let cached = scan_skill_usage_in(&projects, false);
    assert_eq!(cached.get("cached").and_then(Value::as_bool), Some(true));
    assert_eq!(
        cached.get("totalInvocations").and_then(Value::as_i64),
        Some(3)
    );

    write_transcript(
        &projects,
        "p1",
        "c.jsonl",
        &[skill_block_line(
            "2026-01-03T00:00:00.000Z",
            &[("b9", "pptx")],
            r#"{"input_tokens":7}"#,
        )],
    );
    let refreshed = scan_skill_usage_in(&projects, false);
    assert_eq!(
        refreshed.get("cached").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        refreshed.get("totalInvocations").and_then(Value::as_i64),
        Some(4)
    );
    assert_eq!(
        refreshed.get("scannedFiles").and_then(Value::as_i64),
        Some(3)
    );
}

#[test]
fn usage_query_marks_scope_and_joins_installed() {
    let sandbox = Sandbox::new("usage-query");
    let projects = sandbox.home.path().join(".claude").join("projects");
    write_transcript(
        &projects,
        "p1",
        "a.jsonl",
        &[skill_block_line(
            "2026-01-02T00:00:00.000Z",
            &[("u1", "plain")],
            r#"{"input_tokens":10}"#,
        )],
    );
    write_skill(
        &sandbox.home.path().join(".claude").join("skills"),
        "plain",
        "plain",
    );

    let result = skill_usage_query(false);
    assert_eq!(
        result.get("scope").and_then(Value::as_str),
        Some(USAGE_SCOPE_CLAUDE_TRANSCRIPTS)
    );
    assert_eq!(result.get("engine").and_then(Value::as_str), Some("claude"));
    let skills = result.get("skills").and_then(Value::as_array).unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].get("installed"), Some(&json!(true)));
    assert_eq!(
        skills[0].get("skillId").and_then(Value::as_str),
        Some("local:plain")
    );
}

#[test]
fn usage_missing_transcripts_reports_zero_not_fabricated() {
    let sandbox = Sandbox::new("usage-empty");
    let result = skill_usage_query(false);
    assert_eq!(result.get("scannedFiles").and_then(Value::as_i64), Some(0));
    assert_eq!(
        result.get("totalInvocations").and_then(Value::as_i64),
        Some(0)
    );
    assert!(result
        .get("skills")
        .and_then(Value::as_array)
        .map(|skills| skills.is_empty())
        .unwrap_or(false));
    let _ = &sandbox;
}
