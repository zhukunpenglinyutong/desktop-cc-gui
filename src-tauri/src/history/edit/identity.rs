use super::check_document_size;
use serde_json::Value;

fn validate_session_keys(value: &Value, session_id: &str, index: usize) -> Result<bool, String> {
    let mut present = false;
    for key in ["sessionId", "session_id", "sessionID"] {
        if let Some(id) = value.get(key) {
            if id.as_str() != Some(session_id) {
                return Err(format!(
                    "native {key} on line {} belongs to a different session",
                    index + 1
                ));
            }
            present = true;
        }
    }
    Ok(present)
}

// Metadata identities are native facts, not editable conversation text. Other
// fields (including unknown CLI fields) remain byte-for-byte as the user saves.
pub(super) fn validate_native_content(
    engine: &str,
    session_id: &str,
    content: &str,
) -> Result<Option<Value>, String> {
    check_document_size(content.len() as u64)?;
    let expected = match engine {
        "codex" => Some("session_meta"),
        "pi" | "omp" | "dsh" => Some("session"),
        _ => None,
    };
    let mut identity = None;
    let mut rows = 0;
    for (index, line) in content.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .map_err(|e| format!("invalid native JSONL on line {}: {e}", index + 1))?;
        if !value.is_object() {
            return Err(format!("native JSONL line {} must be an object", index + 1));
        }
        rows += 1;
        if expected.is_some() && value.get("type").and_then(Value::as_str) == expected {
            let metadata = if engine == "codex" {
                &value["payload"]
            } else {
                &value
            };
            if metadata.get("id").and_then(Value::as_str) != Some(session_id) {
                return Err(
                    "native session metadata id does not match the selected session".into(),
                );
            }
            if metadata
                .get("cwd")
                .and_then(Value::as_str)
                .is_none_or(|cwd| cwd.trim().is_empty())
            {
                return Err("native session metadata is missing its workspace identity".into());
            }
            let candidate = serde_json::json!({"id": metadata["id"], "cwd": metadata["cwd"]});
            if identity.as_ref().is_some_and(|old| old != &candidate) {
                return Err("native source contains conflicting session metadata".into());
            }
            identity = Some(candidate);
        }
        if matches!(engine, "claude" | "qoder" | "qoder-cn")
            && validate_session_keys(&value, session_id, index)?
        {
            identity = Some(serde_json::json!({"id": session_id}));
        }
    }
    if rows == 0 || (expected.is_some() && identity.is_none()) {
        return Err("native transcript is empty or missing its required session metadata".into());
    }
    Ok(identity)
}

pub(super) fn validate_native_edit(
    engine: &str,
    session_id: &str,
    original: &str,
    content: &str,
) -> Result<(), String> {
    let original_identity = validate_native_content(engine, session_id, original)?;
    let edited_identity = validate_native_content(engine, session_id, content)?;
    if original_identity != edited_identity {
        return Err(
            "native session identity/workspace metadata cannot be changed or removed".into(),
        );
    }
    Ok(())
}
