use super::{check_owner, OpenCodeReadMode, MAX_OPENCODE_MESSAGES, MAX_OPENCODE_PARTS_PER_MESSAGE};
use crate::history::opencode_db::has_table;
use rusqlite::{params, Connection, Statement};
use serde_json::{json, Value};

pub(super) fn messages(
    conn: &Connection,
    session_id: &str,
    mode: OpenCodeReadMode,
) -> Result<Vec<(Value, Vec<Value>)>, String> {
    let mut messages = conn
        .prepare(
            "SELECT id, type, time_created, data FROM session_message
         WHERE session_id=?1 AND type IN ('user', 'assistant') ORDER BY seq DESC, id DESC LIMIT ?2",
        )
        .map_err(|err| err.to_string())?;
    let rows = messages
        .query_map(params![session_id, mode.message_limit() as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(|err| err.to_string())?;
    let mut stored_parts = if has_table(conn, "session_part").map_err(|err| err.to_string())? {
        Some(
            conn.prepare(
                "SELECT data FROM session_part WHERE session_id=?1 AND message_id=?2
             ORDER BY ordinal LIMIT ?3",
            )
            .map_err(|err| err.to_string())?,
        )
    } else {
        None
    };
    let mut result = Vec::new();
    for (index, row) in rows.enumerate() {
        if mode.strict && index >= MAX_OPENCODE_MESSAGES {
            return Err("export_opencode_limit".into());
        }
        let pair = row
            .map_err(|err| err.to_string())
            .and_then(|(id, role, created, raw)| {
                let data: Value = serde_json::from_str(&raw).map_err(|err| err.to_string())?;
                check_owner(&data, "id", &id)?;
                check_owner(&data, "sessionID", session_id)?;
                let parts = if role == "user" {
                    user_parts(conn, session_id, &id, &data, mode)?
                } else {
                    assistant_parts(&data, stored_parts.as_mut(), session_id, &id, mode)?
                };
                let model = data
                    .pointer("/model/id")
                    .or_else(|| data.pointer("/model/modelID"));
                let message = json!({
                    "role": role,
                    "time": {"created": created, "completed": data.pointer("/time/completed")},
                    "modelID": model,
                });
                Ok((message, parts))
            });
        match pair {
            Ok(pair) => result.push(pair),
            Err(err) if mode.strict => return Err(err),
            Err(_) => continue,
        }
    }
    result.reverse();
    Ok(result)
}

fn user_parts(
    conn: &Connection,
    session: &str,
    message: &str,
    data: &Value,
    mode: OpenCodeReadMode,
) -> Result<Vec<Value>, String> {
    use base64::Engine as _;
    let mut parts = Vec::new();
    if let Some(text) = data["text"].as_str().filter(|text| !text.is_empty()) {
        parts.push(json!({"type": "text", "text": text}));
    }
    for file in data["files"].as_array().into_iter().flatten() {
        let Some(mime) = file["mime"]
            .as_str()
            .filter(|mime| mime.starts_with("image/"))
        else {
            continue;
        };
        if let Some(hash) = file["uri"].as_str().and_then(|s| s.strip_prefix("media:")) {
            let bytes = conn.query_row(
                "SELECT CASE WHEN ?4 THEN b.data ELSE NULL END FROM blob b
                 JOIN blob_ref r ON r.hash=b.hash
                 WHERE r.session_id=?1 AND r.message_id=?2 AND b.hash=?3 AND b.mime=?5
                   AND length(b.data) BETWEEN 1 AND ?6",
                params![
                    session,
                    message,
                    hash,
                    mode.part_byte_cap.is_none(),
                    mime,
                    super::super::images::MAX_BLOB_IMAGE_BYTES
                ],
                |r| r.get::<_, Option<Vec<u8>>>(0),
            );
            match bytes {
                Ok(bytes) => {
                    let encoded =
                        base64::engine::general_purpose::STANDARD.encode(bytes.unwrap_or_default());
                    parts.push(json!({"type":"file","mime":mime,"url":format!("data:{mime};base64,{encoded}")}));
                }
                Err(_) if mode.strict => return Err("export_incomplete".into()),
                Err(_) => {}
            }
            continue;
        }
        let url = file["uri"].as_str().map(str::to_owned).or_else(|| {
            file["data"]
                .as_str()
                .map(|base64| format!("data:{mime};base64,{base64}"))
        });
        if let Some(url) = url.filter(|url| url.starts_with("data:")) {
            parts.push(json!({"type": "file", "mime": mime, "url": url}));
        }
    }
    Ok(parts)
}

fn assistant_parts(
    data: &Value,
    stored_parts: Option<&mut Statement<'_>>,
    session_id: &str,
    message_id: &str,
    mode: OpenCodeReadMode,
) -> Result<Vec<Value>, String> {
    let mut parts = Vec::new();
    // Newer releases can split assistant content into ordered session_part rows.
    // Inline messages continue to exist in the same database.
    if let Some(stmt) = stored_parts {
        let rows = stmt
            .query_map(
                params![session_id, message_id, mode.part_limit() as i64],
                |row| row.get::<_, String>(0),
            )
            .map_err(|err| err.to_string())?;
        for (index, row) in rows.enumerate() {
            if mode.strict && index >= MAX_OPENCODE_PARTS_PER_MESSAGE {
                return Err("export_opencode_limit".into());
            }
            let raw = row.map_err(|err| err.to_string())?;
            if mode.part_byte_cap.is_some_and(|cap| raw.len() as u64 > cap) {
                continue;
            }
            match serde_json::from_str(&raw) {
                Ok(part) => parts.push(part),
                Err(err) if mode.strict => return Err(err.to_string()),
                Err(_) => continue,
            }
        }
    }
    if let Some(content) = data["content"].as_array() {
        let remaining = MAX_OPENCODE_PARTS_PER_MESSAGE - parts.len();
        if mode.strict && content.len() > remaining {
            return Err("export_opencode_limit".into());
        }
        parts.extend(content.iter().take(remaining).cloned());
    } else if mode.strict && (parts.is_empty() || data.get("content").is_some()) {
        return Err("export_incomplete".into());
    }
    for part in &mut parts {
        if part["type"] == "tool" {
            let state = &part["state"];
            let failed = state["type"] == "failed"
                || state["status"] == "failed"
                || state["status"] == "error"
                || state["error"].is_object();
            let result = crate::engine::v2_tool_result(state, failed);
            let mut converted = json!({"input":state["input"],"output":result["text"]});
            if failed {
                converted["failedResult"] = result;
            }
            *part = json!({
                "type": "tool",
                "tool": part["name"],
                "callID": part["id"],
                "time": {"start": part.pointer("/time/created")},
                "state": converted,
            });
        }
    }
    if let Some(tokens) = data.get("tokens") {
        parts.push(json!({"type": "step-finish", "v2Usage": crate::engine::v2_usage(tokens)}));
    }
    Ok(parts)
}
