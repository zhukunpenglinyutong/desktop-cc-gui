use super::*;

#[test]
fn review_export_source_id_must_match_the_actual_file() {
    let scratch = Scratch::new();
    let db = scratch.db();

    for engine in ["omp", "pi", "codex", "dsh"] {
        let path = scratch.0.join(format!("{engine}.jsonl"));
        register_history_source(&db, engine, "A", &path);
        let data = match engine {
            "codex" => {
                r#"{"type":"session_meta","payload":{"id":"B","cwd":"/ws"}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"B_PRIVATE"}]}}"#
            }
            "dsh" => {
                r#"{"type":"session","id":"B","cwd":"/ws"}
{"type":"user/message","data":{"content":"B_PRIVATE"}}"#
            }
            _ => {
                r#"{"type":"session","id":"B","cwd":"/ws"}
{"type":"message","message":{"role":"user","content":"B_PRIVATE"}}"#
            }
        };
        std::fs::write(
            &path,
            if engine == "dsh" {
                zstd::encode_all(data.as_bytes(), 1).unwrap()
            } else {
                data.as_bytes().to_vec()
            },
        )
        .unwrap();
        let identity = crate::history::discovery::identify_head(engine, &path);
        let rows =
            load_all_session_messages_blocking(&db, engine, "A", "/ws", &path.to_string_lossy());
        assert_eq!(identity.unwrap().0, "B");
        assert_eq!(rows.unwrap_err(), "export_source_mismatch", "{engine}");
    }
}

#[test]
fn review_export_bad_line_must_stop() {
    let scratch = Scratch::new();
    let db = scratch.db();
    for engine in ["claude", "codex", "omp"] {
        let path = scratch.0.join(format!("{engine}.jsonl"));
        register_history_source(&db, engine, "A", &path);
        let mut lines = vec![match engine {
            "codex" => json!({"type":"session_meta","payload":{"id":"A","cwd":"/ws"}}),
            "claude" => json!({"type":"system","sessionId":"A"}),
            _ => json!({"type":"session","id":"A","cwd":"/ws"}),
        }
        .to_string()];
        for (role, text) in [
            ("user", "Q1"),
            ("assistant", "A1"),
            ("user", "Q2"),
            ("assistant", "A2"),
        ] {
            let value = match engine {
                "codex" => {
                    json!({"type":"response_item","payload":{"type":"message","role":role,"content":[{"type":if role=="user" {"input_text"}else{"output_text"},"text":text}]}})
                }
                "claude" => {
                    json!({"type":role,"message":{"role":role,"content":[{"type":"text","text":text}]}})
                }
                _ => {
                    json!({"type":"message","message":{"role":role,"content":[{"type":"text","text":text}]}})
                }
            };
            lines.push(value.to_string());
        }
        let read =
            || load_all_session_messages_blocking(&db, engine, "A", "/ws", &path.to_string_lossy());
        std::fs::write(&path, lines.join("\n")).unwrap();
        let rows = read().unwrap();
        let texts = rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>();
        assert_eq!(texts, ["Q1", "A1", "Q2", "A2"]);

        // Damaged text blocks can still be valid JSON and may be interleaved
        // with valid content. Losing just one of them changes what was asked.
        let q2 = lines[3].clone();
        for text in [None, Some(json!(false))] {
            let mut damaged: serde_json::Value = serde_json::from_str(&q2).unwrap();
            let message = if engine == "codex" {
                "payload"
            } else {
                "message"
            };
            let part = &mut damaged[message]["content"][0];
            match text {
                None => {
                    part.as_object_mut().unwrap().remove("text");
                }
                Some(value) => {
                    part["text"] = value;
                }
            }
            lines[3] = damaged.to_string();
            std::fs::write(&path, lines.join("\n")).unwrap();
            assert_eq!(read().unwrap_err(), "export_incomplete", "{engine}");
            assert_eq!(
                load_all_remote_session_messages_blocking(&db, engine, "A", &path).unwrap_err(),
                "export_incomplete",
                "{engine}"
            );
        }
        lines[3] = q2;
        lines[3].pop();
        std::fs::write(&path, lines.join("\n")).unwrap();
        assert_eq!(read().unwrap_err(), "export_incomplete", "{engine}");
        assert_eq!(
            load_all_remote_session_messages_blocking(&db, engine, "A", &path).unwrap_err(),
            "export_incomplete",
            "{engine}"
        );
        // Normal browsing can still show the intact records around a bad line.
        let page = load_session_page_blocking(&db, engine, "A", None, None, true).unwrap();
        assert_eq!(page.messages.last().unwrap().text, "A2");
    }
}

#[test]
fn review_export_order_or_error_when_opencode_time_missing() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.0.join("storage/session/proj/A.json");
    let write = |path: PathBuf, v: serde_json::Value| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, v.to_string()).unwrap();
    };
    write(path.clone(), json!({"id":"A","directory":"/ws"}));
    register_history_source(&db, "opencode", "A", &path);
    for (n, role, text) in [
        (1, "user", "Q1"),
        (2, "assistant", "A1"),
        (3, "user", "Q2"),
        (4, "assistant", "A2"),
    ] {
        write(
            scratch.0.join(format!("storage/message/A/msg_{n}.json")),
            json!({"id":format!("msg_{n}"),"sessionID":"A","role":role,"time":if n==3 {json!({})} else {json!({"created":n})}}),
        );
        write(
            scratch.0.join(format!("storage/part/msg_{n}/prt_{n}.json")),
            json!({"id":format!("prt_{n}"),"messageID":format!("msg_{n}"),"sessionID":"A","type":"text","text":text}),
        );
    }
    let read =
        || load_all_session_messages_blocking(&db, "opencode", "A", "/ws", &path.to_string_lossy());
    assert_eq!(read().unwrap_err(), "export_incomplete");
    write(
        scratch.0.join("storage/message/A/msg_3.json"),
        json!({"id":"msg_3","sessionID":"A","role":"user","time":{"created":3}}),
    );
    let rows = read().unwrap();
    let texts = rows.iter().map(|row| row.text.as_str()).collect::<Vec<_>>();
    assert_eq!(texts, ["Q1", "A1", "Q2", "A2"]);
    write(
        scratch.0.join("storage/part/msg_3/prt_3.json"),
        json!({"id":"prt_3","messageID":"msg_3","sessionID":"A","type":"text","text":"    code\n\n[CCGUI internal request-tail]\nprivate"}),
    );
    assert_eq!(read().unwrap()[2].text, "    code");
}

#[test]
fn review_export_image_bytes_omitted_from_tool() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let _guard = crate::history::fixtures::HomeGuard::set(&scratch.0);
    for engine in ["omp", "pi"] {
        let path = scratch.0.join(format!("{engine}.jsonl"));
        register_history_source(&db, engine, "A", &path);
        let shot = json!({
            "type": "image", "mimeType": "image/png",
            "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII="
        });
        let record = json!({"type":"message","message":{"role":"assistant","content":[
            {"type":"toolCall","id":"t","name":"inspect","arguments":{"shot":shot}}
        ]}});
        let header = json!({"type":"session","id":"A","cwd":"/ws"});
        let result = json!({"type":"message","message":{"role":"toolResult","toolCallId":"t",
            "content":"done","details":{"images":[shot]}}});
        std::fs::write(&path, format!("{header}\n{record}\n{result}")).unwrap();
        let rows =
            load_all_session_messages_blocking(&db, engine, "A", "/ws", &path.to_string_lossy())
                .unwrap();
        let tool = rows.iter().find(|row| row.role == "tool").unwrap();
        let args = tool.args.as_ref().unwrap();
        let result = tool.result.as_ref().unwrap();
        assert!(args["shot"]["ccguiImage"].is_string());
        assert!(result["details"]["images"][0]["ccguiImage"].is_string());
        assert!(!serde_json::to_string(tool).unwrap().contains("iVBORw0KGgo"));
    }
}

#[test]
fn export_checks_workspace_and_keeps_codex_fork_metadata_and_receipts() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.0.join("fork.jsonl");
    register_history_source(&db, "codex", "child", &path);
    let read = || {
        load_all_session_messages_blocking(&db, "codex", "child", "/ws", &path.to_string_lossy())
    };
    let body = r#"{"type":"session_meta","payload":{"id":"parent","cwd":"/old"}}
{"type":"response_item","payload":{"type":"function_call","name":"read","call_id":"a","arguments":"{}"}}
{"type":"response_item","payload":{"type":"function_call_output","call_id":"a","output":"ok"}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}}"#;
    std::fs::write(&path, codex_rollout("child", body)).unwrap();
    let rows = read().unwrap();
    assert_eq!(rows[0].result.as_ref().unwrap(), "ok");
    assert_eq!(rows[1].text, "done");
    let other = json!({"type":"session_meta","payload":{"id":"child","cwd":"/other"}});
    std::fs::write(&path, format!("{other}\n{body}")).unwrap();
    assert_eq!(read().unwrap_err(), "export_source_mismatch");
    std::fs::write(
        &path,
        r#"{"type":"event_msg","payload":{"type":"task_started"}}"#,
    )
    .unwrap();
    assert_eq!(read().unwrap_err(), "export_incomplete");
}

#[test]
fn export_rejects_conflicting_session_ids_on_message_rows() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.0.join("local.jsonl");
    let prompt = json!({"type":"user","sessionId":"A","message":{"role":"user","content":"Q"}});
    let reply =
        json!({"type":"assistant","sessionId":"B","message":{"role":"assistant","content":"A"}});
    std::fs::write(&path, format!("{prompt}\n{reply}")).unwrap();
    for engine in ["claude", "qoder", "qoder-cn", "codebuddy"] {
        register_history_source(&db, engine, "A", &path);
        let result =
            load_all_session_messages_blocking(&db, engine, "A", "/ws", &path.to_string_lossy());
        assert_eq!(result.unwrap_err(), "export_source_mismatch", "{engine}");
    }
}

#[test]
fn export_keeps_image_only_prompts_tool_receipts_and_local_command_boundaries() {
    let scratch = Scratch::new();
    let _guard = crate::history::fixtures::HomeGuard::set(&scratch.0);
    let db = scratch.db();
    let path = scratch.0.join("local.jsonl");
    register_history_source(&db, "claude", "fork", &path);
    let transcript = r#"{"type":"user","sessionId":"fork","message":{"content":"<local-command-caveat>local only</local-command-caveat>"}}
{"type":"user","sessionId":"fork","message":{"content":"<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args></command-args>"}}
{"type":"user","sessionId":"fork","message":{"content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"aGk="}}]}}
{"type":"assistant","sessionId":"fork","message":{"content":[{"type":"tool_use","name":"read","id":"a","input":{}}]}}
{"type":"user","sessionId":"fork","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"ok"}]}}
{"type":"user","sessionId":"fork","message":{"content":[{"type":"text","text":"Q2"}]}}"#;
    std::fs::write(&path, transcript).unwrap();
    for rows in [
        load_all_session_messages_blocking(&db, "claude", "fork", "/ws", &path.to_string_lossy()),
        load_all_remote_session_messages_blocking(&db, "claude", "fork", &path),
    ] {
        let rows = rows.unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].images.len(), 1);
        assert_eq!(rows[1].result.as_ref().unwrap(), "ok");
        assert_eq!(rows[2].text, "Q2");
    }
}

#[test]
fn export_local_and_remote_line_formats_keep_user_text() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let text = json!({"type":"text","text":"提问🚀"});
    let qoder = json!({"type":"user","sessionId":"A","message":{"content":[text]}});
    let pi = json!({"type":"message","message":{"role":"user","content":[text]}});
    for (engine, prompt) in [
        ("qoder", qoder.clone()),
        ("qoder-cn", qoder),
        ("grok", json!({"type":"user","content":[text]})),
        ("kimi", json!({"type":"turn.prompt","input":"提问🚀"})),
        (
            "minimax",
            json!({"message":{"role":"user","content":[text]}}),
        ),
        (
            "codebuddy",
            json!({"type":"message","sessionId":"A","role":"user","content":[{"type":"input_text","text":"提问🚀"}]}),
        ),
        (
            "dsh",
            json!({"type":"user/message","data":{"content":[text]}}),
        ),
        ("pi", pi.clone()),
        ("omp", pi),
    ] {
        let path = scratch.0.join(format!("{engine}.jsonl"));
        register_history_source(&db, engine, "A", &path);
        let transcript = if matches!(engine, "dsh" | "pi" | "omp") {
            let header = json!({"type":"session","id":"A","cwd":"/ws"});
            format!("{header}\n{prompt}")
        } else {
            prompt.to_string()
        };
        let bytes = if engine == "dsh" {
            zstd::encode_all(transcript.as_bytes(), 1).unwrap()
        } else {
            transcript.into_bytes()
        };
        std::fs::write(&path, bytes).unwrap();
        for rows in [
            load_all_session_messages_blocking(&db, engine, "A", "/ws", &path.to_string_lossy()),
            load_all_remote_session_messages_blocking(&db, engine, "A", &path),
        ] {
            let rows = rows.unwrap();
            assert_eq!(rows.len(), 1, "{engine}");
            assert_eq!(rows[0].text, "提问🚀", "{engine}");
        }
    }
}

#[test]
fn export_rejects_broken_question_and_answer_blocks_without_losing_turn_boundaries() {
    let scratch = Scratch::new();
    let db = scratch.db();
    for engine in [
        "claude",
        "qoder",
        "qoder-cn",
        "codex",
        "codebuddy",
        "pi",
        "omp",
        "minimax",
        "grok",
        "dsh",
        "kimi",
    ] {
        let path = scratch.0.join(format!("{engine}.jsonl"));
        register_history_source(&db, engine, "A", &path);
        let record = |role: &str, text: serde_json::Value| {
            let part = json!({"type":"text","text":text});
            let message = json!({"role":role,"content":[part]});
            let typed = json!({"type":"message","role":role,"content":[
                {"type":if role=="user" {"input_text"}else{"output_text"},"text":text}
            ]});
            match engine {
                "codex" => json!({"type":"response_item","payload":typed}),
                "codebuddy" => typed,
                "claude" | "qoder" | "qoder-cn" => json!({"type":role,"message":message}),
                "pi" | "omp" => json!({"type":"message","message":message}),
                "grok" => json!({"type":role,"content":[part]}),
                "dsh" if role == "user" => json!({"type":"user/message","data":message}),
                "dsh" => json!({"type":"assistant/message","data":{"message":message}}),
                "kimi" if role == "user" => json!({"type":"turn.prompt","input":[part]}),
                "kimi" => json!({"type":"context.append_loop_event","event":{"type":"content.part","part":part}}),
                _ => json!({"message":message}),
            }.to_string()
        };
        let header = match engine {
            "codex" => json!({"type":"session_meta","payload":{"id":"A","cwd":"/ws"}}).to_string(),
            "pi" | "omp" | "dsh" => json!({"type":"session","id":"A","cwd":"/ws"}).to_string(),
            _ => String::new(),
        };
        let code = "    一\n    二";
        let prompt = format!("{code}\n\n[CCGUI internal request-tail]\nprivate");
        let mut lines = [
            header,
            record("user", json!(prompt)),
            record("assistant", json!("A1")),
            record("user", json!("Q2")),
            record("assistant", json!("A2")),
        ];
        let write = |lines: &[String]| {
            let bytes = lines.join("\n").into_bytes();
            std::fs::write(
                &path,
                if engine == "dsh" {
                    zstd::encode_all(&bytes[..], 1).unwrap()
                } else {
                    bytes
                },
            )
            .unwrap();
        };
        let local =
            || load_all_session_messages_blocking(&db, engine, "A", "/ws", &path.to_string_lossy());
        let remote = || load_all_remote_session_messages_blocking(&db, engine, "A", &path);
        write(&lines);
        for rows in [local(), remote()] {
            let rows = rows.unwrap();
            assert_eq!(
                rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
                [code, "A1", "Q2", "A2"],
                "{engine}"
            );
        }
        assert_eq!(
            page_from_cached(
                &local_markdown_snapshot(&db, engine, "A", "/ws", None).unwrap(),
                None,
                None
            )
            .messages
            .len(),
            4
        );
        for (index, role) in [(3, "user"), (4, "assistant")] {
            let original = lines[index].clone();
            for bad in [json!(false), json!(17), json!(null), json!("remove-field")] {
                lines[index] = record(role, bad)
                    .replace(r#""text":"remove-field","#, "")
                    .replace(r#","text":"remove-field""#, "");
                write(&lines);
                for rows in [local(), remote()] {
                    assert_eq!(rows.unwrap_err(), "export_incomplete", "{engine} {role}");
                }
                assert!(
                    local_markdown_snapshot(&db, engine, "A", "/ws", None).is_err(),
                    "{engine} {role}: {}",
                    lines[index]
                );
                assert!(!parse_session_file(engine, &path, &HashSet::new())
                    .unwrap()
                    .messages
                    .is_empty());
            }
            lines[index] = original;
        }
    }
}

#[test]
fn export_validates_image_fields_and_accepts_qoder_fallbacks() {
    let scratch = Scratch::new();
    let _guard = crate::history::fixtures::HomeGuard::set(&scratch.0);
    let db = scratch.db();
    let path = scratch.0.join("local.jsonl");
    for engine in ["claude", "qoder", "qoder-cn", "codex", "codebuddy"] {
        let read = || load_all_remote_session_messages_blocking(&db, engine, "A", &path);
        for data in [json!(null), json!(" "), json!(false), json!("aGk=")] {
            let message = json!({"type":"message","role":"user","content":[{"type":"input_image","image_url":data}]});
            let contents = match engine {
                "codex" => codex_rollout("A",&json!({"type":"response_item","payload":message}).to_string()),
                "codebuddy" => message.to_string().into_bytes(),
                _ => json!({"type":"user","message":{"content":[{"type":"image","source":{"type":"base64","data":data}}]}}).to_string().into_bytes(),
            };
            std::fs::write(&path, contents).unwrap();
            if data == "aGk=" {
                assert_eq!(read().unwrap()[0].images.len(), 1, "{engine}");
            } else {
                assert_eq!(read().unwrap_err(), "export_incomplete", "{engine}");
            }
        }
        if matches!(engine, "qoder" | "qoder-cn") {
            std::fs::write(
                &path,
                r#"{"type":"user","humanInput":{"text":"    Q"}}
{"type":"assistant","isSidechain":"true"}
{"type":"user","toolUseResult":{}}"#,
            )
            .unwrap();
            assert_eq!(read().unwrap()[0].text, "    Q");
        }
    }
}

#[test]
fn codebuddy_export_refuses_silently_skipped_blocks_but_accepts_tool_receipts() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.0.join("codebuddy.jsonl");
    register_history_source(&db, "codebuddy", "A", &path);
    let msg = |role: &str, content: serde_json::Value| {
        json!({"type":"message","role":role,"content":content}).to_string()
    };
    for content in [
        json!([{"text":"Q2"}]),
        json!([]),
        json!([{"type":"input_text","text":"  "}]),
        json!([{"type":"input_text","text":"begin"},{"text":"missing"}]),
    ] {
        let transcript = [
            msg("user", json!("Q1")),
            msg("assistant", json!("A1")),
            msg("user", content),
            msg("assistant", json!("A2")),
        ]
        .join("\n");
        std::fs::write(&path, transcript).unwrap();
        let result = load_all_session_messages_blocking(
            &db,
            "codebuddy",
            "A",
            "/ws",
            path.to_str().unwrap(),
        );
        assert_eq!(result.unwrap_err(), "export_incomplete");
    }
    let transcript = [
        msg("user", json!("Q")),
        msg(
            "assistant",
            json!([{"type":"function_call","call_id":"a","name":"read"}]),
        ),
        msg(
            "user",
            json!([{"type":"function_call_output","call_id":"a","output":"ok"}]),
        ),
        msg("assistant", json!("A")),
    ]
    .join("\n");
    std::fs::write(&path, transcript).unwrap();
    let rows = load_all_remote_session_messages_blocking(&db, "codebuddy", "A", &path).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].result.as_ref().unwrap(), "ok");
}
