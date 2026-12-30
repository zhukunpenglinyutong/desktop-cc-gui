use super::{
    content_text, extractor_for, fold::collect_rows, normalize_extracted_row, open_line_reader,
    strip_internal_prompt_tail, type_str, BufRead, HashSet, ImageMode, LineRow, LineRows, Message,
    Path, Value,
};

/// Validate ownership on the very stream we export. Normal timeline reads
/// tolerate broken records, but skipping one prompt here can silently join
/// answers from two different turns.
pub(in crate::history) fn export_line_messages(
    engine: &str,
    path: &Path,
    accepted: &HashSet<String>,
    session_id: &str,
    matches_workspace: impl Fn(&str) -> Result<bool, String>,
) -> Result<Vec<Message>, String> {
    let _guard = (engine == "codex")
        .then(|| crate::history::codex_image_budget::read_guard(path))
        .transpose()?;
    let counts_only = matches!(engine, "omp" | "pi" | "dsh");
    let mode = if counts_only {
        ImageMode::SkipDataUrls
    } else {
        ImageMode::Collect
    };
    let extract = extractor_for(engine, mode);
    let reader = open_line_reader(engine, path)?;
    let mut parsed = collect_rows(|emit| -> Result<(), String> {
        let mut saw_header = false;
        for line in reader.lines() {
            let line = line.map_err(|_| "export_incomplete")?;
            let line = line.trim_start_matches('\u{feff}').trim();
            if line.is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(line).map_err(|_| "export_incomplete")?;
            if !value.is_object() {
                return Err("export_incomplete".into());
            }
            let kind = type_str(&value);
            // Older native Codex forks replay the parent's session_meta after
            // their own. As in discovery and forking, the first one owns the file.
            let header = match (engine, kind) {
                ("codex", "session_meta") if !saw_header => Some(&value["payload"]),
                ("omp" | "pi" | "dsh", "session") => Some(&value),
                _ => None,
            };
            if let Some(header) = header {
                if header["id"].as_str().map(str::trim) != Some(session_id) {
                    return Err("export_source_mismatch".into());
                }
                if let Some(cwd) = header.get("cwd") {
                    if !matches_workspace(cwd.as_str().ok_or("export_incomplete")?.trim())? {
                        return Err("export_source_mismatch".into());
                    }
                }
                saw_header = true;
            }
            validate_record(engine, session_id, &value)?;
            let mut rows = extract(&value);
            // CodeBuddy emits rows immediately, including valid tool receipts.
            // An empty result for a conversation message would erase a turn.
            if engine == "codebuddy"
                && kind == "message"
                && matches!(value["role"].as_str(), Some("user" | "assistant"))
                && rows.is_empty()
            {
                return Err("export_incomplete".into());
            }
            if counts_only {
                count_user_images(&value, &mut rows)?;
            }
            for row in rows {
                if let Some(row) = normalize_export_row(row, accepted) {
                    emit(row);
                }
            }
        }
        if !saw_header && (counts_only || engine == "codex") {
            return Err("export_incomplete".into());
        }
        // Flush the Codex extractor's deferred assistant row, as in walk_lines.
        for row in extract(&Value::Null) {
            if let Some(row) = normalize_export_row(row, accepted) {
                emit(row);
            }
        }
        Ok(())
    })?;
    crate::history::images::externalize_messages(&mut parsed.messages);
    Ok(parsed.messages)
}

fn validate_record(engine: &str, session_id: &str, value: &Value) -> Result<(), String> {
    if matches!(engine, "claude" | "qoder" | "qoder-cn" | "codebuddy") {
        for key in ["sessionId", "session_id", "sessionID"] {
            if value
                .get(key)
                .is_some_and(|id| id.as_str() != Some(session_id))
            {
                return Err("export_source_mismatch".into());
            }
        }
    }
    let kind = type_str(value);
    let content = match (engine, kind) {
        ("codex" | "claude" | "omp" | "pi" | "dsh" | "qoder" | "qoder-cn" | "codebuddy", "") => {
            return Err("export_incomplete".into())
        }
        ("claude" | "qoder" | "qoder-cn", "user" | "assistant") => {
            if value["isMeta"] == true {
                return Ok(());
            }
            let content = &value["message"]["content"];
            if engine != "claude" {
                // Qoder excludes sidechains and carries receipts outside the
                // ordinary prompt. A typed prompt can also be humanInput-only.
                if super::qoder::qoder_is_sidechain(value)
                    || (kind == "user" && value.get("toolUseResult").is_some())
                {
                    return Ok(());
                }
                if kind == "user" && content.is_null() {
                    return validate_nonempty(&value["humanInput"]["text"]);
                }
            }
            content
        }
        ("codex", "response_item") => {
            return match type_str(&value["payload"]) {
                "message" => validate_message(engine, &value["payload"]),
                "" => Err("export_incomplete".into()),
                _ => Ok(()),
            }
        }
        ("codebuddy", "message") => return validate_message(engine, value),
        ("omp" | "pi", "message") => return validate_message(engine, &value["message"]),
        ("minimax", _) if value.get("message").is_some() => {
            return validate_message(engine, &value["message"])
        }
        ("dsh", "user/message") => &value["data"]["content"],
        ("dsh", "assistant/message") => &value["data"]["message"]["content"],
        ("grok", "user") if value.get("synthetic_reason").is_none() => &value["content"],
        ("grok", "assistant") => {
            if value["content"].is_null() && value["tool_calls"].is_array() {
                return Ok(());
            }
            &value["content"]
        }
        ("kimi", "turn.prompt") => &value["input"],
        ("kimi", "context.append_loop_event") if type_str(&value["event"]) == "content.part" => {
            return validate_part(engine, &value["event"]["part"]);
        }
        _ => return Ok(()),
    };
    validate_content(engine, content)
}

fn validate_message(engine: &str, message: &Value) -> Result<(), String> {
    match message["role"].as_str().ok_or("export_incomplete")? {
        "" => Err("export_incomplete".into()),
        "user" | "assistant" => validate_content(engine, &message["content"]),
        _ => Ok(()), // developer, toolResult and other non-conversation records
    }
}

fn validate_content(engine: &str, content: &Value) -> Result<(), String> {
    if engine == "minimax" && !content.is_array() {
        return Err("export_incomplete".into());
    }
    if content.is_string() {
        return Ok(());
    }
    // content_text also reads object-wrapped text and parts.
    let parts = content.get("parts").unwrap_or(content);
    if let Some(parts) = parts.as_array() {
        for part in parts {
            // CodeBuddy's array adapter dispatches on type. Unlike the
            // plain content_text fallback it cannot consume untyped text.
            if engine == "codebuddy" && content.is_array() && type_str(part).is_empty() {
                return Err("export_incomplete".into());
            }
            validate_part(engine, part)?;
        }
        Ok(())
    } else {
        validate_text(&content["text"])
    }
}

fn validate_text(text: &Value) -> Result<(), String> {
    text.as_str()
        .map(|_| ())
        .ok_or_else(|| "export_incomplete".into())
}

// Validate only the fields used by the native adapter. Tool receipts do not
// need a text field, and DSH can log a bare image_url placeholder.
fn validate_part(engine: &str, part: &Value) -> Result<(), String> {
    let image = match (engine, type_str(part)) {
        (_, "text" | "input_text" | "output_text") => return validate_text(&part["text"]),
        (_, "") if !part.is_string() => return validate_text(&part["text"]),
        ("claude" | "qoder" | "qoder-cn", "image") => &part["source"]["data"],
        ("codex" | "codebuddy", "input_image") => &part["image_url"],
        ("pi" | "omp", "image") => &part["data"],
        _ => return Ok(()),
    };
    validate_nonempty(image)
}

fn validate_nonempty(value: &Value) -> Result<(), String> {
    if value.as_str().is_some_and(|data| !data.trim().is_empty()) {
        Ok(())
    } else {
        Err("export_incomplete".into())
    }
}

/// Preserve image-only prompts without resolving remote blob paths locally.
fn count_user_images(value: &Value, rows: &mut LineRows) -> Result<(), String> {
    let content = match type_str(value) {
        "user/message" => &value["data"]["content"],
        "message" if value["message"]["role"] == "user" => &value["message"]["content"],
        _ => return Ok(()),
    };
    let count = content.as_array().map_or(0, |parts| {
        parts
            .iter()
            .filter(|part| matches!(type_str(part), "image" | "image_url" | "input_image"))
            .count()
    });
    if rows.is_empty() && count > 0 && content_text(Some(content)).trim().is_empty() {
        rows.push(LineRow::new(
            "user",
            String::new(),
            value["time"].as_i64().map(|t| t.to_string()),
        ));
    }
    if type_str(value) == "message" && rows.is_empty() {
        return Err("export_incomplete".into());
    }
    for row in rows.iter_mut().filter(|row| row.role == "user") {
        row.images = vec![String::new(); count];
    }
    Ok(())
}

pub(super) fn normalize_export_row(row: LineRow, accepted: &HashSet<String>) -> Option<LineRow> {
    let original =
        (row.role == "user" && row.text.starts_with([' ', '\t'])).then(|| row.text.clone());
    let mut row = normalize_extracted_row(row, accepted)?;
    if let Some(text) = original {
        let visible = strip_internal_prompt_tail(&text);
        if visible.trim() == row.text {
            row.text = visible.trim_end_matches(['\r', '\n']).to_owned();
        }
    }
    Some(row)
}
