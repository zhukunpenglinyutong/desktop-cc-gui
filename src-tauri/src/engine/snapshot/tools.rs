use super::{hash, FileState, Stamp, Turn, FILE_LIMIT};
use crate::engine::EngineEvent;
use serde_json::Value;
use std::sync::LazyLock;

pub(super) enum Mutation<'a> {
    Write(&'a str),
    Replace(&'a Value),
    Remove,
    Create(&'a str),
    Delete(&'a str),
    Patch(&'a str),
}

impl Mutation<'_> {
    pub(super) fn expected(
        self,
        before: Option<FileState>,
    ) -> Option<(Option<FileState>, Option<String>)> {
        let after = match self {
            Self::Write(content) if content.len() <= FILE_LIMIT => Some(hash(content.as_bytes())),
            Self::Replace(args) => {
                let bytes = &before.as_ref()?.bytes;
                let original = std::str::from_utf8(bytes).ok()?;
                let updated = replace_text(original, args).or_else(|| {
                    // Some tools accept LF arguments while preserving a CRLF file.
                    let lf = original.replace("\r\n", "\n");
                    if lf == original || lf.contains('\r') {
                        return None;
                    }
                    replace_text(&lf, args).map(|text| text.replace('\n', "\r\n"))
                })?;
                if updated.len() > FILE_LIMIT {
                    return None;
                }
                Some(hash(updated.as_bytes()))
            }
            Self::Remove => None,
            Self::Create(content) if content.len() <= FILE_LIMIT => {
                let bytes = content.as_bytes();
                return before
                    .as_ref()
                    .is_none_or(|file| file.bytes == bytes)
                    .then(|| (None, Some(hash(bytes))));
            }
            Self::Delete(content) if content.len() <= FILE_LIMIT => {
                let bytes = content.as_bytes();
                let original = match before {
                    Some(file) if file.bytes == bytes => file,
                    Some(_) => return None,
                    // A completed delete may be reported after unlink. Codex
                    // records the bytes but doesn't record the file mode.
                    None => before_image(bytes.to_vec(), if cfg!(unix) { 0o600 } else { 0 }),
                };
                return Some((Some(original), None));
            }
            Self::Patch(diff) if diff.len() <= 2 * FILE_LIMIT => {
                let observed = before?;
                let current = std::str::from_utf8(&observed.bytes).ok()?;
                if let Some(next) = apply_patch(current, diff, false) {
                    return Some((Some(observed), Some(hash(next.as_bytes()))));
                }
                // Some App Server versions emit the item after applying it.
                let original = apply_patch(current, diff, true)?;
                return Some((
                    Some(before_image(original.into_bytes(), observed.stamp.mode)),
                    Some(observed.stamp.hash),
                ));
            }
            _ => return None,
        };
        Some((before, after))
    }
}

fn str_arg<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
}

fn replace_text(before: &str, args: &Value) -> Option<String> {
    let edits = args.get("edits").and_then(Value::as_array);
    let edits = edits
        .map(Vec::as_slice)
        .unwrap_or(std::slice::from_ref(args));
    let mut text = before.to_owned();
    for edit in edits.iter().take(65) {
        let old = str_arg(
            edit,
            &["old_string", "oldString", "oldText", "old_text", "old"],
        )?;
        let new = str_arg(
            edit,
            &["new_string", "newString", "newText", "new_text", "new"],
        )?;
        if old.is_empty() || new.len() > FILE_LIMIT {
            return None;
        }
        let count = text.matches(old).count();
        let all = edit
            .get("replace_all")
            .or_else(|| edit.get("replaceAll"))
            .and_then(Value::as_bool)
            == Some(true);
        if count == 0
            || (!all && count != 1)
            || text
                .len()
                .saturating_add(new.len().saturating_sub(old.len()).saturating_mul(count))
                > FILE_LIMIT
        {
            return None;
        }
        text = text.replace(old, new);
    }
    (edits.len() <= 64).then_some(text)
}

fn succeeded(result: &Value) -> bool {
    !matches!(
        result["status"].as_str(),
        Some("failed" | "error" | "cancelled" | "rejected" | "declined")
    ) && !result
        .get("error")
        .is_some_and(|error| !error.is_null() && error != false)
        && result["success"] != false
        && result["isError"] != true
        && result["is_error"] != true
        && result["exitCode"].as_i64().is_none_or(|code| code == 0)
}

fn call_key(name: &str, tool_call_id: Option<&str>) -> String {
    match tool_call_id {
        Some(id) => format!("id:{id}"),
        None => format!("tool:{}", name.to_ascii_lowercase()),
    }
}

pub(super) fn observe(turn: &mut Turn, event: &EngineEvent) {
    let (name, args, result, path, id) = match event {
        EngineEvent::ToolSettled { name, tool_call_id } => {
            turn.complete(&call_key(name, tool_call_id.as_deref()), false);
            return;
        }
        EngineEvent::Message {
            text,
            args,
            result,
            path,
            tool_call_id,
            ..
        } => (
            text,
            args.as_ref(),
            result.as_ref(),
            path.as_deref(),
            tool_call_id.as_deref(),
        ),
        _ => return,
    };
    if let Some(id) = id.filter(|_| turn.tool_call_ids.len() < super::PATH_LIMIT) {
        turn.tool_call_ids.insert(id.to_owned());
    }
    let name = name.to_ascii_lowercase();
    if name == "apply_patch" && turn.engine == "codex" {
        // The App Server item carries its own status and all of the paths.
        return;
    }
    let key = call_key(&name, id);
    if let Some(result) = result {
        turn.complete(&key, succeeded(result));
        return;
    }
    let Some(args) = args else { return };
    let path = str_arg(
        args,
        &[
            "file_path",
            "filePath",
            "path",
            "absolute_path",
            "absolutePath",
        ],
    )
    .or(path);
    let mutation = match name.as_str() {
        "write" | "write_file" | "writefile" | "write_to_file" | "write_text_file"
        | "create_file" => str_arg(args, &["content", "text"]).map(Mutation::Write),
        "edit" | "multiedit" | "edit_file" | "replace" | "replace_in_file" | "str_replace" => {
            Some(Mutation::Replace(args))
        }
        "delete_file" | "remove_file" | "unlink" => Some(Mutation::Remove),
        "shell" | "bash" | "run_shell_command" | "exec_command" | "command_execution"
        | "apply_patch" | "patch" | "notebookedit" => {
            turn.incomplete = true;
            return;
        }
        _ => return,
    };
    if let (Some(path), Some(mutation)) = (path, mutation) {
        if id.is_none() && turn.pending.contains_key(&key) {
            // This adapter cannot correlate simultaneous calls with the same name.
            for candidate in turn.pending.remove(&key).into_iter().flatten() {
                turn.skip(candidate.path);
            }
            if let Some(relative) = turn
                .root()
                .and_then(|root| super::relative_path(&turn.workspace, root, path))
            {
                turn.skip(relative);
            }
            return;
        }
        turn.prepare(&key, path, mutation);
    } else {
        turn.incomplete = true;
    }
}

pub(super) fn codex_changes(turn: &mut Turn, item: &Value, completed: bool) {
    let Some(id) = item["id"].as_str() else {
        return;
    };
    let key = format!("codex patch:{id}");
    if let Some(changes) = item["changes"].as_array() {
        for change in changes.iter().take(super::PATH_LIMIT) {
            let kind = change["kind"]
                .as_str()
                .or_else(|| change["kind"]["type"].as_str());
            let mutation = match (kind, change["diff"].as_str()) {
                (Some("add"), Some(content)) => Some(Mutation::Create(content)),
                (Some("delete"), Some(content)) => Some(Mutation::Delete(content)),
                (Some("update"), Some(diff)) if change["kind"]["movePath"].is_null() => {
                    Some(Mutation::Patch(diff))
                }
                _ => None,
            };
            if let (Some(path), Some(mutation)) = (change["path"].as_str(), mutation) {
                turn.prepare(&key, path, mutation);
            } else {
                turn.incomplete = true;
            }
        }
        turn.incomplete |= changes.len() > super::PATH_LIMIT;
    }
    if completed {
        turn.complete(&key, item["status"] == "completed");
    }
}

fn before_image(bytes: Vec<u8>, mode: u32) -> FileState {
    FileState {
        stamp: Stamp {
            hash: hash(&bytes),
            modified: std::time::UNIX_EPOCH,
            mode,
        },
        bytes,
    }
}

fn apply_patch(input: &str, diff: &str, reverse: bool) -> Option<String> {
    static HUNK: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@").unwrap()
    });
    let original: Vec<_> = input.split_inclusive('\n').collect();
    let mut lines = diff.split_inclusive('\n').peekable();
    let mut result = String::new();
    let mut cursor = 0;
    let mut had_hunk = false;
    while let Some(&line) = lines.peek() {
        if line.starts_with("--- ")
            || line.starts_with("+++ ")
            || line.starts_with("diff --git ")
            || line.starts_with("index ")
        {
            lines.next();
            continue;
        }
        let captures = HUNK.captures(line)?;
        lines.next();
        let (position, length) = if reverse { (3, 4) } else { (1, 2) };
        let expected = captures
            .get(length)
            .map_or(Some(1), |value| value.as_str().parse::<usize>().ok())?;
        let position = captures[position].parse::<usize>().ok()?;
        let at = position.saturating_sub(usize::from(expected > 0));
        if at < cursor || at > original.len() {
            return None;
        }
        for text in &original[cursor..at] {
            result.push_str(text);
        }
        cursor = at;
        while let Some(&line) = lines.peek() {
            let mut sign = *line.as_bytes().first()?;
            if !matches!(sign, b'+' | b'-' | b' ') {
                break;
            }
            lines.next();
            if reverse {
                sign = match sign {
                    b'+' => b'-',
                    b'-' => b'+',
                    _ => sign,
                };
            }
            let mut body = &line[1..];
            if lines
                .peek()
                .is_some_and(|line| line.starts_with("\\ No newline at end of file"))
            {
                lines.next();
                body = body.strip_suffix('\n').unwrap_or(body);
            }
            if sign != b'+' {
                if original.get(cursor).copied() != Some(body) {
                    return None;
                }
                cursor += 1;
            }
            if sign != b'-' {
                result.push_str(body);
            }
        }
        if expected != cursor - at {
            return None;
        }
        had_hunk = true;
    }
    for text in &original[cursor..] {
        result.push_str(text);
    }
    (had_hunk && result.len() <= FILE_LIMIT).then_some(result)
}
