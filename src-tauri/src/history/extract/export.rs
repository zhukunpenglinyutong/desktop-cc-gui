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
            if counts_only {
                count_user_images(&value, &mut rows)?;
            }
            for row in rows {
                if let Some(row) = normalize_export_row(row, accepted, counts_only) {
                    emit(row);
                }
            }
        }
        if !saw_header && (counts_only || engine == "codex") {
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
    let content = match (engine, type_str(value)) {
        ("codex" | "claude" | "omp" | "pi" | "dsh", "") => return Err("export_incomplete".into()),
        ("claude", "user") if value["isMeta"] != true => &value["message"]["content"],
        ("codex", "response_item") if value["payload"]["type"] == "message" => {
            let role = value["payload"]["role"]
                .as_str()
                .ok_or("export_incomplete")?;
            if role != "user" {
                return Ok(());
            }
            &value["payload"]["content"]
        }
        _ => return Ok(()),
    };
    validate_prompt_content(content)
}

// Only explicitly typed text blocks require a text field. Tool receipts and
// image-only prompts are valid on their own and must stay with their turn.
fn validate_prompt_content(content: &Value) -> Result<(), String> {
    if content.is_string() {
        return Ok(());
    }
    let parts = content.as_array().ok_or("export_incomplete")?;
    if parts
        .iter()
        .any(|part| matches!(type_str(part), "text" | "input_text") && !part["text"].is_string())
    {
        return Err("export_incomplete".into());
    }
    Ok(())
}

/// Preserve image-only prompts without resolving remote blob paths locally.
fn count_user_images(value: &Value, rows: &mut LineRows) -> Result<(), String> {
    let content = match type_str(value) {
        "user/message" => &value["data"]["content"],
        "message" if value["message"]["role"] == "user" => &value["message"]["content"],
        "message" if !value["message"]["role"].is_string() => {
            return Err("export_incomplete".into())
        }
        _ => return Ok(()),
    };
    validate_prompt_content(content)?;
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

fn normalize_export_row(
    row: LineRow,
    accepted: &HashSet<String>,
    preserve_indent: bool,
) -> Option<LineRow> {
    let original = (preserve_indent && row.role == "user" && row.text.starts_with([' ', '\t']))
        .then(|| row.text.clone());
    let mut row = normalize_extracted_row(row, accepted)?;
    if let Some(text) = original {
        let visible = strip_internal_prompt_tail(&text);
        if visible.trim() == row.text {
            row.text = visible.trim_end_matches(['\r', '\n']).to_owned();
        }
    }
    Some(row)
}
