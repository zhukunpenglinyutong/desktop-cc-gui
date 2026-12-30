use super::{
    content_text, extractor_for, fold::collect_rows, normalize_extracted_row, open_line_reader,
    type_str, BufRead, HashSet, ImageMode, LineRow, LineRows, Message, Path, Value,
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
    // The configurable dialog retains timeline images and tool receipts for
    // engines with local image data. Remote blob references must stay lazy.
    let mode = if matches!(engine, "omp" | "pi" | "dsh" | "grok") {
        ImageMode::CountOnly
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
            validate_owner(engine, session_id, &value)?;
            validate_record(engine, &value).map_err(|_| "export_incomplete")?;
            let rows = extract_export_rows(engine, &value, &extract)?;
            for row in rows {
                if let Some(row) = normalize_extracted_row(row, accepted) {
                    emit(row);
                }
            }
        }
        if !saw_header && matches!(engine, "omp" | "pi" | "dsh" | "codex") {
            return Err("export_incomplete".into());
        }
        // Flush the Codex extractor's deferred assistant row, as in walk_lines.
        for row in extract(&Value::Null) {
            if let Some(row) = normalize_extracted_row(row, accepted) {
                emit(row);
            }
        }
        Ok(())
    })?;
    crate::history::images::externalize_messages(&mut parsed.messages);
    // Legacy configurable-export clients count the slots in images. Keep
    // those slots alongside imageCount without loading remote blob data.
    if matches!(engine, "pi" | "omp" | "dsh") {
        for row in &mut parsed.messages {
            if let Some(count) = row.image_count {
                row.images.resize_with(count as usize, String::new);
            }
        }
    }
    Ok(parsed.messages)
}

pub(super) fn validate_owner(engine: &str, session_id: &str, value: &Value) -> Result<(), String> {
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
    Ok(())
}

/// Check the same native envelopes for quick and configurable exports. The
/// latter translates detailed line errors to its existing error key.
pub(super) fn validate_record(engine: &str, value: &Value) -> Result<(), String> {
    if !value.is_object() {
        return Err("export_incomplete".into());
    }
    super::validate_export_message(engine, value)?;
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
            if value["message"]
                .get("role")
                .is_some_and(|role| role != kind)
            {
                return Err("export_incomplete".into());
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

/// Most adapters count while walking typed blocks. DSH and Grok otherwise
/// discard image-only rows, and Pi's assistant adapter handles text and tools.
pub(super) fn extract_export_rows(
    engine: &str,
    value: &Value,
    extract: &super::LineExtractor<'_>,
) -> Result<LineRows, String> {
    let mut rows = extract(value);
    let kind = type_str(value);
    if engine == "codebuddy"
        && kind == "message"
        && matches!(value["role"].as_str(), Some("user" | "assistant"))
        && rows.is_empty()
    {
        return Err("export_incomplete".into());
    }
    let (role, content) = match (engine, kind) {
        ("kimi", "turn.prompt") => ("user", &value["input"]),
        ("minimax", _) => match value["message"]["role"].as_str() {
            Some(role @ ("user" | "assistant")) => (role, &value["message"]["content"]),
            _ => return Ok(rows),
        },
        ("dsh", "user/message") => ("user", &value["data"]["content"]),
        ("dsh", "assistant/message") => ("assistant", &value["data"]["message"]["content"]),
        ("grok", "user" | "assistant") if value.get("synthetic_reason").is_none() => {
            (kind, &value["content"])
        }
        ("pi" | "omp", "message") if value["message"]["role"] == "assistant" => {
            ("assistant", &value["message"]["content"])
        }
        ("pi" | "omp", "message") if value["message"]["role"] == "user" && rows.is_empty() => {
            return Err("export_incomplete".into());
        }
        _ => return Ok(rows),
    };
    let count = content
        .get("parts")
        .unwrap_or(content)
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| matches!(type_str(part), "image" | "image_url" | "input_image"))
        .count();
    let count = if engine == "grok" && role == "user" {
        let annotated = rows
            .iter()
            .find(|row| row.role == role)
            .map_or(0, |row| super::grok::prompt_image_count(&row.text));
        count.max(annotated)
    } else {
        count
    };
    if count > 0 {
        let count = u32::try_from(count).map_err(|_| "export_incomplete")?;
        if let Some(row) = rows.iter_mut().rev().find(|row| row.role == role) {
            // An annotation and a typed image part can describe the same
            // attachment. Prefer the more complete representation.
            row.image_count = Some(count.max(row.images.len() as u32));
        } else if content_text(Some(content)).trim().is_empty() {
            let ts = super::ts_string(value, &["timestamp", "created_at", "createdAt"])
                .or_else(|| value["time"].as_i64().map(|t| t.to_string()));
            rows.insert(
                0,
                LineRow {
                    image_count: Some(count),
                    ..LineRow::new(role, String::new(), ts)
                },
            );
        }
    }
    Ok(rows)
}

pub(super) fn normalize_export_row(
    mut row: LineRow,
    accepted: &HashSet<String>,
) -> Option<LineRow> {
    // Kimi and MiniMax carry their image annotations in the prompt itself.
    if !row.images.is_empty() {
        row.image_count = Some(row.image_count.unwrap_or(0).max(row.images.len() as u32));
        row.images.clear();
    }
    normalize_extracted_row(row, accepted)
}
