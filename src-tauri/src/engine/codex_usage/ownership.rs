//! A live tail can open while the header is still being written.
//! Destructive rewrites always require an explicit matching session ID.

use super::RolloutHeader;
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek};
use std::path::Path;

const FIRST_LINE_READ_LIMIT: u64 = 256 * 1024;

/// Parse exactly the first record. For long instructions, skip unknown fields
/// with serde's streaming deserializer rather than truncating the header or
/// allocating the entire line. A blank first line must never select line two.
pub(crate) fn rollout_header(path: &Path) -> Option<RolloutHeader> {
    #[derive(serde::Deserialize)]
    struct Record {
        r#type: String,
        payload: RolloutHeader,
    }
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut line = Vec::new();
    let n = (&mut reader)
        .take(FIRST_LINE_READ_LIMIT)
        .read_until(b'\n', &mut line)
        .ok()?;
    let record: Record = if n as u64 == FIRST_LINE_READ_LIMIT && !line.ends_with(b"\n") {
        let length = n + reader.skip_until(b'\n').ok()?;
        reader.rewind().ok()?;
        serde_json::from_reader(reader.take(length as u64)).ok()?
    } else {
        serde_json::from_slice(&line).ok()?
    };
    (record.r#type == "session_meta").then_some(record.payload)
}

pub(super) fn rollout_rewrite_owner_matches(path: &Path, thread_id: &str) -> bool {
    rollout_header(path).is_some_and(|header| header.id == thread_id)
}

fn first_line(path: &Path) -> Option<String> {
    let Ok(file) = File::open(path) else {
        return None;
    };
    let mut reader = std::io::BufReader::new(file).take(FIRST_LINE_READ_LIMIT);
    let mut line = String::new();
    if std::io::BufRead::read_line(&mut reader, &mut line).is_err() {
        return None;
    }
    Some(line)
}

pub(super) fn rollout_belongs_to_home(path: &Path, home: &Path) -> bool {
    let Ok(path) = std::fs::canonicalize(path) else {
        return false;
    };
    ["sessions", "archived_sessions"].iter().any(|tree| {
        std::fs::canonicalize(home.join(tree))
            .map(|root| path.starts_with(root))
            .unwrap_or(false)
    })
}

pub(super) fn rollout_owner_matches(path: &Path, thread_id: &str) -> bool {
    let Some(line) = first_line(path) else {
        return false;
    };
    if line.trim().is_empty() {
        return true;
    }
    let Ok(value) = serde_json::from_str::<Value>(&line) else {
        return false;
    };
    if value.get("type").and_then(Value::as_str) != Some("session_meta") {
        return true;
    }
    match value.pointer("/payload/id").and_then(Value::as_str) {
        Some(owner) => owner == thread_id,
        None => true,
    }
}
