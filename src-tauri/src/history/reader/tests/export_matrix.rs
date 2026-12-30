//! The ten line formats share the two export entry points. OpenCode and AGY
//! exercise their tree and protobuf readers in the corresponding adapter tests.
use super::*;
use serde_json::{json, Value};

fn transcript(engine: &str, question: &str) -> Vec<u8> {
    let prompt = json!({"type":"text","text":question});
    let answer = json!({"type":"text","text":"answer"});
    let thought = json!({"type":"thinking","thinking":"ponder"});
    let summary = json!({"type":"reasoning","summary":[{"type":"summary_text","text":"ponder"}]});
    let args = json!({"path":"a"});
    let call =
        json!({"type":"function_call","name":"read","arguments":args.to_string(),"call_id":"c"});
    let receipt = json!({"type":"function_call_output","call_id":"c","output":"done"});
    let header = json!({"type":"session","id":"A","cwd":"/ws"});
    let lines = match engine {
        "claude" | "qoder" => vec![
            json!({"type":"user","message":{"content":[prompt,{"type":"image","source":{"data":"aGk="}}]}}),
            json!({"type":"assistant","message":{"content":[thought,
                {"type":"tool_use","name":"read","id":"c","input":args}]}}),
            json!({"type":"user","toolUseResult":{},"message":{"content":[
                {"type":"tool_result","tool_use_id":"c","content":"done"}]}}),
            json!({"type":"assistant","message":{"content":[answer]}}),
        ],
        "codebuddy" | "codex" => {
            let mut items = vec![json!({"type":"message","role":"user","content":[
                {"type":"input_text","text":question},
                {"type":"input_image","image_url":"data:image/png;base64,aGk="}]})];
            if engine == "codex" {
                items.push(summary);
            }
            items.extend([
                call,
                receipt,
                json!({"type":"message","role":"assistant",
                "content":[{"type":"output_text","text":"answer"}]}),
            ]);
            if engine == "codebuddy" {
                items
            } else {
                let mut records =
                    vec![json!({"type":"session_meta","payload":{"id":"A","cwd":"/ws"}})];
                records.extend(
                    items
                        .into_iter()
                        .map(|item| json!({"type":"response_item","payload":item})),
                );
                records
            }
        }
        "pi" | "omp" | "minimax" => {
            let mut records = Vec::new();
            let parts = if engine == "minimax" {
                let annotated = crate::engine::images::minimax_prompt_with_images(
                    question,
                    &["a.png".into()],
                    Path::new("/ws"),
                );
                json!([{"type":"text","text":annotated}])
            } else {
                records.push(header);
                json!([prompt,{"type":"image","data":"aGk="}])
            };
            records.extend([
                json!({"type":"message","message":{"role":"user","content":parts}}),
                json!({"type":"message","message":{"role":"assistant","content":[thought,
                    {"type":"toolCall","name":"read","arguments":args,"id":"c"}]}}),
                json!({"type":"message","message":{"role":"toolResult","toolCallId":"c",
                    "content":[{"type":"text","text":"done"}]}}),
                json!({"type":"message","message":{"role":"assistant","content":[answer]}}),
            ]);
            records
        }
        "grok" => vec![
            json!({"type":"user","content":format!("<image_files>\n1. /ws/a.png\n</image_files>\n\n<user_query>{question}</user_query>")}),
            summary,
            json!({"type":"assistant","content":null,"tool_calls":[{"id":"c",
                "function":{"name":"read","arguments":args.to_string()}}]}),
            json!({"type":"tool","tool_call_id":"c","content":"done"}),
            json!({"type":"assistant","content":[answer]}),
        ],
        "kimi" => {
            let part = |block: Value| json!({"type":"context.append_loop_event","event":{"type":"content.part","part":block}});
            let annotated = crate::engine::images::kimi_prompt_with_images(
                question,
                &["a.png".into()],
                Path::new("/ws"),
            );
            vec![
                json!({"type":"turn.prompt","input":annotated}),
                part(json!({"type":"think","think":"ponder"})),
                part(json!({"type":"tool_call","id":"c","name":"read","arguments":args})),
                part(json!({"type":"tool_result","tool_call_id":"c","content":"done"})),
                part(answer),
            ]
        }
        "dsh" => vec![
            header,
            json!({"type":"user/message","data":{"content":[prompt,{"type":"image_url"}]}}),
            json!({"type":"assistant/message","data":{"message":{"content":[answer]}}}),
        ],
        _ => unreachable!(),
    };
    let bytes = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        .into_bytes();
    if engine == "dsh" {
        zstd::encode_all(&bytes[..], 1).unwrap()
    } else {
        bytes
    }
}

fn assert_exports(engine: &str) {
    let scratch = Scratch::new();
    let _home = crate::history::fixtures::HomeGuard::set(&scratch.0);
    let db = scratch.db();
    let path = scratch.path("session.jsonl");
    register_history_source(&db, engine, "A", &path);
    let question = "explain `</user_query>` 😀\n~~~html\n<pre>\n~~~\nAfter";
    let bytes = transcript(engine, question);
    std::fs::write(&path, &bytes).unwrap();
    for snapshot in [
        local_markdown_snapshot(&db, engine, "A", "/ws", path.to_str()).unwrap(),
        markdown_snapshot_from_source(engine, Some("A"), &HashSet::new(), &bytes).unwrap(),
    ] {
        let page = page_from_cached(&snapshot, None, None);
        let rows = page.messages;
        assert_eq!(rows.len(), 2, "{engine}");
        assert_eq!(rows[0].text, question, "{engine}");
        assert_eq!(rows[0].image_count, Some(1), "{engine}");
        assert!(rows[0].images.is_empty());
        assert_eq!(rows[1].text, "answer");
    }
    for rows in [
        load_all_session_messages_blocking(&db, engine, "A", "/ws", &path.to_string_lossy())
            .unwrap(),
        load_all_remote_session_messages_blocking(&db, engine, "A", &path).unwrap(),
    ] {
        assert_eq!(rows[0].text, question);
        assert_eq!(
            rows[0].image_count.unwrap_or(rows[0].images.len() as u32),
            1
        );
        if matches!(engine, "pi" | "omp" | "dsh") {
            assert_eq!(rows[0].images, [""]);
        }
        assert_eq!(rows.last().unwrap().text, "answer");
        let thoughts: Vec<_> = rows.iter().filter(|r| r.role == "thinking").collect();
        if matches!(engine, "codebuddy" | "dsh") {
            assert!(thoughts.is_empty());
        } else {
            assert_eq!(thoughts.len(), 1, "{engine}");
            assert_eq!(thoughts[0].text, "ponder");
        }
        let tools: Vec<_> = rows.iter().filter(|r| r.role == "tool").collect();
        if engine == "dsh" {
            assert!(tools.is_empty()); // DSH history exposes no tool receipts.
        } else {
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0].tool_call_id.as_deref(), Some("c"), "{engine}");
            assert_eq!(tools[0].args.as_ref().unwrap()["path"], "a");
            assert!(tools[0]
                .result
                .as_ref()
                .unwrap()
                .to_string()
                .contains("done"));
        }
    }
}

macro_rules! line_engine {
    ($($engine:ident),*) => {$(
        #[test]
        fn $engine() { assert_exports(stringify!($engine)); }
    )*};
}
line_engine!(claude, codex, pi, omp, minimax, qoder, codebuddy, grok, kimi, dsh);

#[test]
fn quick_rejects_conflicting_line_owners() {
    for engine in ["pi", "omp", "dsh", "claude", "qoder", "codebuddy"] {
        let data = if matches!(engine, "pi" | "omp" | "dsh") {
            transcript(engine, "wrong session")
        } else {
            json!({"type":"message","sessionId":"A"})
                .to_string()
                .into_bytes()
        };
        let result = markdown_snapshot_from_source(engine, Some("B"), &HashSet::new(), &data);
        assert!(
            result
                .err()
                .is_some_and(|e| e.contains("export_source_mismatch")),
            "{engine}"
        );
    }
}

#[test]
fn quick_rejects_a_moved_catalog_entry_before_reading_it() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.path("current.jsonl");
    register_history_source(&db, "kimi", "A", &path);
    for (workspace, file) in [("/other", None), ("/ws", Some("old.jsonl"))] {
        let result = local_markdown_snapshot(&db, "kimi", "A", workspace, file);
        assert_eq!(result.err().as_deref(), Some("export_source_mismatch"));
    }
}

#[test]
fn typed_image_only_questions_stay_visible_without_resolving_paths() {
    for (engine, record) in [
        (
            "kimi",
            json!({"type":"turn.prompt","input":[{"type":"image_url","image_url":{"url":"file:///a.png"}}]}),
        ),
        (
            "minimax",
            json!({"message":{"role":"user","content":[{"type":"image","data":"aGk="}]}}),
        ),
    ] {
        let snapshot =
            markdown_snapshot_from_bytes(engine, &HashSet::new(), record.to_string().as_bytes())
                .unwrap();
        let page = page_from_cached(&snapshot, None, None);
        assert_eq!(page.messages.len(), 1, "{engine}");
        assert_eq!(page.messages[0].image_count, Some(1));
        assert!(page.messages[0].text.is_empty() && page.messages[0].images.is_empty());
    }
}

#[test]
fn quoted_image_markers_are_not_attachments() {
    for (engine, marker) in [
        ("kimi", crate::engine::images::KIMI_IMAGE_MARKER),
        ("minimax", crate::engine::images::MINIMAX_IMAGE_MARKER),
    ] {
        let question = format!("~~~html{marker}<image path=\"example\"></image>\n~~~\nAfter");
        let bytes = transcript(engine, &question);
        let snapshot = markdown_snapshot_from_bytes(engine, &HashSet::new(), &bytes).unwrap();
        let page = page_from_cached(&snapshot, None, None);
        assert_eq!(page.messages[0].text, question);
        assert_eq!(page.messages[0].image_count, Some(1));
    }
}

#[test]
fn qoder_anonymous_tool_does_not_steal_the_next_id() {
    let data = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"first"},{"type":"tool_use","name":"second","id":"b"}]}}
{"type":"user","toolUseResult":{},"message":{"content":[{"type":"tool_result","tool_use_id":"b","content":"second only"}]}}"#;
    let scratch = Scratch::new();
    let path = scratch.path("qoder.jsonl");
    std::fs::write(&path, data).unwrap();
    let rows =
        load_all_remote_session_messages_blocking(&scratch.db(), "qoder", "A", &path).unwrap();
    assert!(rows[0].tool_call_id.is_none() && rows[0].result.is_none());
    assert_eq!(rows[1].tool_call_id.as_deref(), Some("b"));
    assert_eq!(rows[1].result, Some(json!("second only")));
}

#[test]
fn pasted_command_tags_are_literal_inside_examples() {
    let question = "~~~xml\n<command-message>model</command-message>\n<command-name>/model</command-name>\n~~~\nAfter";
    let data = transcript("claude", question);
    let snapshot = markdown_snapshot_from_bytes("claude", &HashSet::new(), &data).unwrap();
    assert_eq!(
        page_from_cached(&snapshot, None, None).messages[0].text,
        question
    );
}
