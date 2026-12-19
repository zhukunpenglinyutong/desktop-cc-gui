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
                // An add notification is not evidence that an observed file was absent.
                return before.is_none().then(|| (None, Some(hash(bytes))));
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

fn skip_raw_path(turn: &mut Turn, raw: &str) {
    match turn
        .root()
        .and_then(|root| super::relative_path(&turn.workspace, root, raw))
    {
        Some(relative) => turn.skip(relative),
        None => turn.incomplete = true,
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
            if kind == Some("update") {
                if let Some(move_path) = change["kind"]["movePath"]
                    .as_str()
                    .filter(|path| !path.trim().is_empty())
                {
                    // A rename cannot be reversed by a single-path snapshot.
                    // Mark both ends so preview and earlier turns treat them
                    // as conflicts.
                    match change["path"].as_str() {
                        Some(source) => skip_raw_path(turn, source),
                        None => turn.incomplete = true,
                    }
                    skip_raw_path(turn, move_path);
                    continue;
                }
            }
            let mutation = match (kind, change["diff"].as_str()) {
                (Some("add"), Some(content)) => Some(Mutation::Create(content)),
                (Some("delete"), Some(content)) => Some(Mutation::Delete(content)),
                (Some("update"), Some(diff)) => Some(Mutation::Patch(diff)),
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
        if let Some(changes) = item["changes"].as_array() {
            let retained = changes
                .iter()
                .take(super::PATH_LIMIT)
                .filter_map(|change| change["path"].as_str())
                .filter_map(|path| {
                    turn.root()
                        .and_then(|root| super::relative_path(&turn.workspace, root, path))
                })
                .collect::<Vec<_>>();
            let omitted = turn
                .pending
                .get(&key)
                .into_iter()
                .flatten()
                .filter(|candidate| {
                    !retained
                        .iter()
                        .any(|path| super::same_path(path, &candidate.path))
                })
                .map(|candidate| candidate.path.clone())
                .collect::<Vec<_>>();
            for path in omitted {
                turn.skip(path);
            }
        }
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

#[cfg(test)]
mod tests {
    use super::super::{
        fs, persistence, preview, restore, text_sha256_hex, Db, SnapshotAnchor, Turn,
    };
    use super::codex_changes;
    use serde_json::json;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::Arc;

    const PROMPT: &str = "继续";
    const FIRST: &str = "2025-12-10T10:00:00Z";
    const SECOND: &str = "2025-12-10T10:03:00Z";

    struct Workspace(PathBuf);

    impl Workspace {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("ccgui-codex-tools-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(dunce::canonicalize(path).unwrap())
        }

        fn turn(&self) -> Turn {
            let db = Arc::new(Db::open_at(&self.0.join("undo.db")).unwrap());
            let id = uuid::Uuid::new_v4().to_string();
            let mut turn = Turn::new(&db, "codex", &self.0, None, PROMPT, &id);
            turn.codex_turn_id = Some(id);
            turn
        }

        fn save(&self, turn: &mut Turn, session: &str, timestamp: &str) {
            turn.started_at_ms = crate::history::parse_ts_ms_str(timestamp).unwrap();
            let id = turn.codex_turn_id.clone().unwrap();
            let path = self.0.join(format!("{session}.jsonl"));
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap();
            for row in [
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":id}}),
                json!({"type":"response_item","timestamp":timestamp,"payload":{
                    "type":"message","role":"user","content":[{"type":"input_text","text":PROMPT}]
                }}),
                json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id}}),
            ] {
                writeln!(file, "{row}").unwrap();
            }
            turn.db
                .0
                .lock()
                .execute(
                    "INSERT OR IGNORE INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms)
                     VALUES (?1, ?2, ?3, ?4, 0, 0)",
                    rusqlite::params![
                        turn.engine.as_str(),
                        session,
                        self.0.to_str().unwrap(),
                        path.to_str().unwrap()
                    ],
                )
                .unwrap();
            persistence::save(turn, session, &self.0).unwrap();
        }
    }

    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn anchor(timestamp: &str) -> SnapshotAnchor {
        SnapshotAnchor {
            user_text_sha256: text_sha256_hex(PROMPT),
            transcript_timestamp: Some(timestamp.into()),
            live_turn_id: None,
        }
    }

    #[test]
    fn completed_file_change_skips_paths_omitted_from_final_changes() {
        let ws = Workspace::new();
        let root = &ws.0;
        let mut turn = ws.turn();
        let start = json!({
            "id": "batch-1",
            "status": "inProgress",
            "changes": [
                {"path": "me.txt", "kind": {"type": "add"}, "diff": "me"},
                {"path": "other.txt", "kind": {"type": "add"}, "diff": "other"},
            ],
        });
        codex_changes(&mut turn, &start, false);
        fs::write(root.join("me.txt"), "me").unwrap();
        fs::write(root.join("other.txt"), "other").unwrap();
        let done = json!({
            "id": "batch-1",
            "status": "completed",
            "changes": [
                {"path": "me.txt", "kind": {"type": "add"}, "diff": "me"},
            ],
        });
        codex_changes(&mut turn, &done, true);
        ws.save(&mut turn, "session", FIRST);

        let plan = preview(&turn.db, root, "codex", "session", root, &anchor(FIRST)).unwrap();
        assert_eq!(plan.files, ["me.txt"]);
        assert_eq!(plan.conflicts, ["other.txt"]);
        assert!(plan.incomplete);
        let report = restore(
            &turn.db,
            root,
            "codex",
            "session",
            root,
            &anchor(FIRST),
            &plan.files,
        )
        .unwrap();
        assert_eq!(report.reverted, ["me.txt"]);
        assert!(!root.join("me.txt").exists());
        assert_eq!(fs::read(root.join("other.txt")).unwrap(), b"other");
    }

    #[test]
    fn status_only_completed_file_change_preserves_planned_paths() {
        let ws = Workspace::new();
        let root = &ws.0;
        let mut turn = ws.turn();
        let start = json!({
            "id": "batch-legacy",
            "status": "inProgress",
            "changes": [
                {"path": "me.txt", "kind": {"type": "add"}, "diff": "me"},
                {"path": "other.txt", "kind": {"type": "add"}, "diff": "other"},
            ],
        });
        codex_changes(&mut turn, &start, false);
        fs::write(root.join("me.txt"), "me").unwrap();
        fs::write(root.join("other.txt"), "other").unwrap();
        let done = json!({"id": "batch-legacy", "status": "completed"});
        codex_changes(&mut turn, &done, true);
        ws.save(&mut turn, "session", FIRST);

        let plan = preview(&turn.db, root, "codex", "session", root, &anchor(FIRST)).unwrap();
        assert_eq!(plan.files, ["me.txt", "other.txt"]);
        assert!(plan.conflicts.is_empty());
        assert!(!plan.incomplete);
        let report = restore(
            &turn.db,
            root,
            "codex",
            "session",
            root,
            &anchor(FIRST),
            &plan.files,
        )
        .unwrap();
        assert_eq!(report.reverted, ["me.txt", "other.txt"]);
        assert!(!root.join("me.txt").exists());
        assert!(!root.join("other.txt").exists());
    }

    #[test]
    fn codex_rename_conflicts_with_both_paths_and_blocks_earlier_delete_restore() {
        let ws = Workspace::new();
        let root = &ws.0;
        let mut first = ws.turn();
        fs::write(root.join("list.txt"), "v1\n").unwrap();
        let delete = json!({
            "id": "delete-1",
            "status": "inProgress",
            "changes": [{"path": "list.txt", "kind": {"type": "delete"}, "diff": "v1\n"}],
        });
        codex_changes(&mut first, &delete, false);
        fs::remove_file(root.join("list.txt")).unwrap();
        let deleted = json!({
            "id": "delete-1",
            "status": "completed",
            "changes": [{"path": "list.txt", "kind": {"type": "delete"}, "diff": "v1\n"}],
        });
        codex_changes(&mut first, &deleted, true);
        ws.save(&mut first, "first-session", FIRST);
        let approved =
            preview(&first.db, root, "codex", "first-session", root, &anchor(FIRST)).unwrap();
        assert_eq!(approved.files, ["list.txt"]);

        let mut second = ws.turn();
        fs::write(root.join("renamed.txt"), "v1\n").unwrap();
        let rename = json!({
            "id": "rename-1",
            "status": "completed",
            "changes": [{
                "path": "list.txt",
                "kind": {"type": "update", "movePath": "renamed.txt"},
                "diff": "",
            }],
        });
        codex_changes(&mut second, &rename, true);
        ws.save(&mut second, "second-session", SECOND);

        let second_plan =
            preview(&second.db, root, "codex", "second-session", root, &anchor(SECOND)).unwrap();
        assert!(second_plan.files.is_empty());
        assert_eq!(second_plan.conflicts, ["list.txt", "renamed.txt"]);
        assert!(second_plan.incomplete);

        let stale =
            preview(&first.db, root, "codex", "first-session", root, &anchor(FIRST)).unwrap();
        assert!(stale.files.is_empty());
        assert_eq!(stale.conflicts, ["list.txt"]);
        let report = restore(
            &first.db,
            root,
            "codex",
            "first-session",
            root,
            &anchor(FIRST),
            &approved.files,
        )
        .unwrap();
        assert!(report.reverted.is_empty());
        assert_eq!(report.conflicts, ["list.txt"]);
        assert!(!root.join("list.txt").exists());
        assert_eq!(fs::read(root.join("renamed.txt")).unwrap(), b"v1\n");
    }
}
