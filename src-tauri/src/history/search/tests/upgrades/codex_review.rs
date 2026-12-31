use super::*;
use crate::history::{internal_frame_hash, reader::load_session_page_blocking, scan_summary_file};
use serde_json::json;

const FRAME: &str =
    r#"<CCGUI_INTERNAL_sample>{"note":"hiddenpayload隐藏"}</CCGUI_INTERNAL_sample>"#;

fn split_frame() -> (&'static str, &'static str) {
    FRAME.split_at(FRAME.find("hiddenpayload").unwrap())
}

fn codex_split_lines(between: &[String], suffix: &str) -> Vec<String> {
    let (left, right) = split_frame();
    let mut lines = vec![
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"a"}}).to_string(),
        codex_assistant_line(&format!("before{left}")),
    ];
    lines.extend_from_slice(between);
    lines.push(codex_assistant_line(&format!("{right}{suffix}")));
    lines
}

fn register_frame(db: &crate::db::Db) {
    db.record_accepted_internal_frame_hash("codex", "legacy", &internal_frame_hash(FRAME), "/ws")
        .unwrap();
}

fn assert_payload_hidden(db: &crate::db::Db) {
    // Exercise both trigram FTS and the short-query LIKE fallback.
    for term in ["hiddenpayload", "隐藏", "CCGUI_INTERNAL_sample"] {
        assert!(
            search(db, term, None, None).unwrap().hits.is_empty(),
            "{term}"
        );
    }
    for term in ["before", "after"] {
        for hit in search(db, term, None, None).unwrap().hits {
            let snippet: String = hit.snippet.iter().map(|part| part.text.as_str()).collect();
            assert!(
                !snippet.contains("hiddenpayload") && !snippet.contains("隐藏"),
                "{snippet}"
            );
        }
    }
}

fn check_recorded_split(between: &[String], suffix: &str) {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = write_session_file(&scratch, "split.jsonl", &codex_split_lines(between, suffix));
    register_codex_file(&db, &path, 2);
    register_frame(&db);
    let page = load_session_page_blocking(&db, "codex", "legacy", None, None, true).unwrap();
    let (hashes, _) = db.accepted_internal_frames("codex", "legacy").unwrap();
    let summary = scan_summary_file("codex", &path, &hashes).unwrap();
    assert_eq!(index_pending(&db).unwrap(), 1);
    assert_payload_hidden(&db);
    assert_eq!(page.messages.len(), 2);
    assert_eq!(page.messages[0].text, "before");
    assert!(
        page.messages[1].text == suffix,
        "the full suffix must survive"
    );
    assert_eq!(
        summary.preview,
        suffix.chars().take(120).collect::<String>()
    );
    for term in ["before", "after"] {
        assert_eq!(
            search(&db, term, None, None).unwrap().hits.len(),
            1,
            "{term}"
        );
    }
    if !between.is_empty() {
        assert_eq!(
            page.messages[0].usage.as_ref().unwrap()["total_tokens"],
            4200
        );
        assert!(page.messages[1].usage.is_none());
    }
}

fn token_count() -> String {
    json!({"type":"event_msg","payload":{"type":"token_count",
        "info":{"last_token_usage":{"total_tokens":4200}}}})
    .to_string()
}

#[test]
fn codex_review_split_frame_usage() {
    check_recorded_split(&[token_count()], "after");
}

#[test]
fn codex_review_split_frame_long_suffix() {
    let suffix = format!("{}after", "x".repeat(64 * 1024 - "after".len()));
    check_recorded_split(&[], &suffix);
}

#[test]
fn codex_review_split_frame_preserves_unconfirmed_text_and_request_boundaries() {
    for boundary in ["unconfirmed", "new turn", "tool"] {
        let scratch = Scratch::new();
        let db = scratch.db();
        let mut between = vec![token_count()];
        match boundary {
            "new turn" => {
                between.push(
                    json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"a"}})
                        .to_string(),
                );
                between.push(
                    json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"b"}})
                        .to_string(),
                );
            }
            "tool" => between.push(
                json!({"type":"response_item","payload":{
                    "type":"function_call","call_id":"call-1","name":"inspect","arguments":"{}"
                }})
                .to_string(),
            ),
            _ => {}
        }
        let path = write_session_file(
            &scratch,
            "boundary.jsonl",
            &codex_split_lines(&between, "after"),
        );
        register_codex_file(&db, &path, 2);
        if boundary != "unconfirmed" {
            register_frame(&db);
        }
        let page = load_session_page_blocking(&db, "codex", "legacy", None, None, true).unwrap();
        let body: String = page
            .messages
            .iter()
            .filter(|m| m.role == "assistant")
            .map(|m| m.text.as_str())
            .collect();
        assert_eq!(body, format!("before{FRAME}after"), "{boundary}");
        assert_eq!(index_pending(&db).unwrap(), 1);
        for term in ["hiddenpayload", "隐藏"] {
            assert_eq!(
                search(&db, term, None, None).unwrap().hits.len(),
                1,
                "{boundary} {term}"
            );
        }
    }
}

fn check_late_registration(offline: bool) {
    let scratch = Scratch::new();
    let db = scratch.db();
    let mut lines = codex_split_lines(&[], "after");
    lines.push(codex_assistant_line("ordinaryanswer 普通正文"));
    lines.push(codex_assistant_line(
        r#"<CCGUI_INTERNAL_other>{"note":"shownexample"}</CCGUI_INTERNAL_other>"#,
    ));
    let path = write_session_file(&scratch, "registered-late.jsonl", &lines);
    register_codex_file(&db, &path, 4);
    assert_eq!(index_pending(&db).unwrap(), 1);
    for term in ["hiddenpayload", "隐藏"] {
        assert_eq!(search(&db, term, None, None).unwrap().hits.len(), 1);
    }
    register_frame(&db);
    assert_eq!(pending_count(&db).unwrap(), 1);
    if offline {
        std::fs::rename(&path, path.with_extension("offline")).unwrap();
        assert_eq!(index_pending(&db).unwrap(), 0);
        assert_eq!(pending_count(&db).unwrap(), 0);
    }
    assert_payload_hidden(&db);
    assert_eq!(
        search(&db, "ordinaryanswer", None, None)
            .unwrap()
            .hits
            .len(),
        1
    );
    assert_eq!(
        search(&db, "shownexample", None, None).unwrap().hits.len(),
        1
    );
    if offline {
        std::fs::rename(path.with_extension("offline"), &path).unwrap();
        db.0.lock()
            .execute("UPDATE sessions SET file_mtime_ms=file_mtime_ms+1", [])
            .unwrap();
    }
    assert_eq!(index_pending(&db).unwrap(), 1);
    assert_payload_hidden(&db);
    for term in ["before", "after", "ordinaryanswer", "shownexample"] {
        assert_eq!(
            search(&db, term, None, None).unwrap().hits.len(),
            1,
            "{term}"
        );
    }
    assert_eq!(pending_count(&db).unwrap(), 0);
    assert_eq!(index_pending(&db).unwrap(), 0);
}

#[test]
fn codex_review_split_frame_before_reindex() {
    check_late_registration(false);
}

#[test]
fn codex_review_split_frame_failed_reindex() {
    check_late_registration(true);
}

#[test]
fn codex_review_legacy_frame_upgrade() {
    let (left, right) = split_frame();
    for engine in ["claude", "pi", "omp"] {
        for version in ["5", "failed:5", "6", "failed:6"] {
            let scratch = Scratch::new();
            let db = scratch.db();
            let lines = [format!("before{left}"), format!("{right}after")].map(|text| {
                if engine == "claude" {
                    claude_assistant_line(&text)
                } else {
                    json!({"type":"message","message":{"role":"assistant","content":text}})
                        .to_string()
                }
            });
            let path = write_session_file(&scratch, "legacy.jsonl", &lines);
            let (size, mtime) = crate::history::stat_signature(&path).unwrap();
            db.0.lock().execute(
                "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,message_count)
                 VALUES(?1,'legacy','/ws',?2,?3,?4,2)",
                rusqlite::params![engine, path.to_string_lossy(), size, mtime],
            ).unwrap();
            assert_eq!(index_pending(&db).unwrap(), 1);
            assert_eq!(
                search(&db, "hiddenpayload", None, None).unwrap().hits.len(),
                1
            );
            {
                let conn = db.0.lock();
                conn.execute(
                    "INSERT INTO accepted_internal_frames(engine,session_id,frame_hash,workspace_path)
                     VALUES(?1,'legacy',?2,'/ws')",
                    rusqlite::params![engine, internal_frame_hash(FRAME)],
                ).unwrap();
                conn.execute("UPDATE fts_state SET version=?1", [version])
                    .unwrap();
            }
            let page = load_session_page_blocking(&db, engine, "legacy", None, None, true).unwrap();
            let body: Vec<_> = page.messages.iter().map(|m| m.text.as_str()).collect();
            assert_eq!(body, ["before", "after"], "{engine} {version}");
            assert_eq!(pending_count(&db).unwrap(), 1, "{engine} {version}");
            assert_payload_hidden(&db);
            assert_eq!(index_pending(&db).unwrap(), 1, "{engine} {version}");
            assert_payload_hidden(&db);
            for term in ["before", "after"] {
                assert_eq!(
                    search(&db, term, None, None).unwrap().hits.len(),
                    1,
                    "{engine} {term}"
                );
            }
            assert_eq!(pending_count(&db).unwrap(), 0);
            assert_eq!(index_pending(&db).unwrap(), 0);
        }
    }
}

const SOURCE: &str = "MEMORY.md:2-4|note=[来源]";

fn citation(entry: &str) -> String {
    format!("<oai-mem-citation><citation_entries>{entry}</citation_entries></oai-mem-citation>")
}

fn check_citation_projection(raw: &str, visible: &str, terms: &[&str]) {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = write_session_file(&scratch, "citations.jsonl", &[codex_assistant_line(raw)]);
    register_codex_file(&db, &path, 1);
    let page = load_session_page_blocking(&db, "codex", "legacy", None, None, true).unwrap();
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].text, raw);
    let summary = scan_summary_file("codex", &path, &Default::default()).unwrap();
    assert_eq!(index_pending(&db).unwrap(), 1);
    let hits: Vec<_> = terms
        .iter()
        .map(|term| search(&db, term, None, None).unwrap().hits.len())
        .collect();
    let expected_hits: Vec<_> = terms
        .iter()
        .map(|&term| usize::from(visible.contains(term)))
        .collect();
    let preview = visible.trim().chars().take(120).collect::<String>();
    assert_eq!(
        (summary.preview, hits),
        (preview, expected_hits),
        "search terms {terms:?}"
    );
}

#[test]
fn codex_review_invalid_citation() {
    for entry in [
        "MEMORY.md:2-4|note=[来源]原样保留",
        "invalidreference 无效来源",
    ] {
        let raw = format!("示例\n\n{}", citation(entry));
        check_citation_projection(
            &raw,
            &raw,
            &["来源", "原样保留", "invalidreference", "oai-mem-citation"],
        );
    }
}

#[test]
fn codex_review_markdown_examples() {
    let footer = citation(SOURCE);
    for marker in ["- ~~~xml\n  ", "~~~xml\n", "```xml\n"] {
        let example = format!("{marker}{footer}");
        check_citation_projection(
            &example,
            &example,
            &["MEMORY.md", "来源", "oai-mem-citation"],
        );
    }
    let body = format!("- ~~~xml\n  {footer}\n  ~~~\n\n检查结束。");
    let raw = format!("{body}\n\n{}", citation("MEMORY.md:9-11|note=[真实来源]"));
    check_citation_projection(
        &raw,
        &body,
        &["MEMORY.md:2-4", "检查结束", "真实来源", "MEMORY.md:9-11"],
    );
}

#[test]
fn codex_review_source_only_citations() {
    let spaced = citation("MEMORY.md: 2 - 4 |note=[来源]");
    check_citation_projection(
        &format!("已完成\n\n{spaced}"),
        "已完成",
        &["已完成", "MEMORY.md", "来源"],
    );
    let first = citation(SOURCE);
    let second = citation("HISTORY.md:7-11|note=[另一处]");
    check_citation_projection(
        &format!("检查完成\n\n{first}\n\n{second}"),
        "检查完成",
        &["检查完成", "MEMORY.md", "HISTORY.md", "来源"],
    );
}

fn legacy_summary_lines(answer: &str) -> [String; 4] {
    [
        codex_assistant_line("上轮结论"),
        codex_assistant_line(answer),
        json!({"type":"token_usage_record","payload":{"response_id":"response-a"}}).to_string(),
        json!({"type":"compacted","payload":{"compaction_response_id":"response-a",
            "message":"恢复提示\n旧会话摘要"}})
        .to_string(),
    ]
}

#[test]
fn codex_review_double_citation_summary() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let answer = format!(
        "旧会话摘要\n\n{}\n\n{}",
        citation(SOURCE),
        citation("HISTORY.md:7-11|note=[另一处]")
    );
    let path = write_session_file(&scratch, "double.jsonl", &legacy_summary_lines(&answer));
    register_codex_file(&db, &path, 3);
    let page = load_session_page_blocking(&db, "codex", "legacy", None, None, true).unwrap();
    let summary = scan_summary_file("codex", &path, &Default::default()).unwrap();
    assert_eq!(index_pending(&db).unwrap(), 1);
    let hits = search(&db, "旧会话摘要", None, None).unwrap();
    assert_eq!(
        (
            summary.preview.as_str(),
            summary.message_count,
            page.messages.len(),
            hits.total_messages
        ),
        ("上轮结论", 2, 2, 2)
    );
    assert_eq!(page.messages[1].role, "context_summary");
    assert_eq!(page.messages[1].text, answer);
    assert_eq!(hits.hits.len(), 1);
    assert_eq!(hits.hits[0].role, "context_summary");
    for term in ["MEMORY.md", "HISTORY.md", "来源", "另一处"] {
        assert!(
            search(&db, term, None, None).unwrap().hits.is_empty(),
            "{term}"
        );
    }
}

#[test]
fn codex_review_invalid_citation_does_not_merge_an_ordinary_answer_into_a_summary() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let answer = format!(
        "旧会话摘要\n\n{}",
        citation("MEMORY.md:2-4|note=[来源]原样保留")
    );
    let path = write_session_file(&scratch, "ordinary.jsonl", &legacy_summary_lines(&answer));
    register_codex_file(&db, &path, 3);
    let page = load_session_page_blocking(&db, "codex", "legacy", None, None, true).unwrap();
    assert_eq!(page.messages.len(), 3);
    assert_eq!(page.messages[1].role, "assistant");
    assert_eq!(page.messages[1].text, answer);
    assert_eq!(page.messages[2].role, "__compact_summary__");
    let summary = scan_summary_file("codex", &path, &Default::default()).unwrap();
    assert_eq!(summary.preview, answer);
    assert_eq!(index_pending(&db).unwrap(), 1);
    let hits = search(&db, "原样保留", None, None).unwrap();
    assert_eq!(hits.hits.len(), 1);
    assert_eq!(hits.hits[0].role, "assistant");
}

#[test]
fn codex_review_shared_citation_cases() {
    let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../../../tests/fixtures/codex-citations.json"
    ))
    .unwrap();
    for case in cases {
        let raw = case["raw"].as_str().unwrap();
        let visible = case["visible"].as_str().unwrap();
        assert_eq!(
            crate::history::extract::visible_codex_answer(raw),
            visible.trim_end(),
            "{}",
            case["name"]
        );
    }
}
