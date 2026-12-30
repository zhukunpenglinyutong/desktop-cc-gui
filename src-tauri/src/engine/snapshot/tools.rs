use super::{hash, FileState, Turn, FILE_LIMIT, PATH_LIMIT};
use crate::engine::{
    codex_app::{codex_item_failed, final_file_change_failed},
    EngineEvent,
};
use serde_json::Value;
use std::collections::HashMap;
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
                    // A late diff has bytes but no proof of the old owner,
                    // mode or ACL. Retain the touch, never synthesize access.
                    _ => return None,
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
                let mut before = observed;
                let after_hash = before.stamp.hash.clone();
                before.bytes = original.into_bytes();
                before.stamp.hash = hash(&before.bytes);
                before.stamp.identity = None;
                // The reverse diff proves bytes, not who could access the
                // original file. Never use the new inode as that proof.
                before.stamp.security = None;
                before.stamp.modified = std::time::UNIX_EPOCH;
                return Some((Some(before), Some(after_hash)));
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
    !codex_item_failed(result)
        && result.get("status").is_none_or(|status| {
            matches!(
                status.as_str(),
                Some("completed" | "complete" | "success" | "succeeded" | "ok" | "done")
            )
        })
        && ["exitCode", "exit_code"].iter().all(|key| {
            let code = &result[*key];
            code.is_null() || code.as_i64() == Some(0)
        })
}

// A single-file tool must have one unambiguous proposal. Retain only its
// path and digest so a contradictory receipt can still revoke the write.
pub(super) struct ToolPlan {
    path: String,
    digest: String,
}

fn complete_tool(turn: &mut Turn, key: &str, success: bool) {
    if !success && !turn.pending.contains_key(key) {
        if let Some(plan) = turn.tool_plans.get(key) {
            turn.skip(plan.path.clone());
        }
    }
    turn.complete(key, success);
}

fn call_key(name: &str, tool_call_id: Option<&str>) -> String {
    match tool_call_id {
        Some(id) => format!("id:{}:{id}", name.to_ascii_lowercase()),
        None => format!("tool:{}", name.to_ascii_lowercase()),
    }
}

pub(super) fn observe(turn: &mut Turn, event: &EngineEvent) {
    let (name, args, result, path, id) = match event {
        EngineEvent::ToolSettled { name, tool_call_id } => {
            complete_tool(turn, &call_key(name, tool_call_id.as_deref()), false);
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
    if matches!(
        name.as_str(),
        "shell"
            | "bash"
            | "run_shell_command"
            | "exec_command"
            | "command_execution"
            | "apply_patch"
            | "patch"
            | "notebookedit"
    ) {
        turn.mark_path_evidence_incomplete();
        return;
    }
    if let Some(result) = result {
        complete_tool(turn, &key, succeeded(result));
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
        _ => return,
    };
    if let (Some(path), Some(mutation)) = (path, mutation) {
        let Some(relative) = turn.note_touch(path) else {
            return;
        };
        if id.is_some() {
            let digest = hash(&serde_json::to_vec(args).expect("JSON tool arguments"));
            if let Some(plan) = turn.tool_plans.get(&key) {
                if plan.path != relative || plan.digest != digest {
                    turn.skip(plan.path.clone());
                    turn.skip(relative);
                }
                return;
            }
            if turn.tool_plans.len() >= super::EVIDENCE_LIMIT {
                turn.mark_path_evidence_incomplete();
                return;
            }
            turn.tool_plans.insert(
                key.clone(),
                ToolPlan {
                    path: relative.clone(),
                    digest,
                },
            );
        } else if turn.pending.contains_key(&key) {
            // This adapter cannot correlate simultaneous calls with the same name.
            for candidate in turn.pending.remove(&key).into_iter().flatten() {
                turn.skip(candidate.path);
            }
            turn.skip(relative);
            return;
        }
        turn.prepare_path(&key, relative, mutation);
    } else if let Some(path) = path {
        if let Some(relative) = turn.note_touch(path) {
            turn.skip(relative);
        }
    } else {
        turn.mark_path_evidence_incomplete();
    }
}

// Keep the operation and a digest of the exact payload, never a second copy
// of the file or patch. Different diffs can produce the same after-image.
#[derive(PartialEq, Eq)]
enum CodexEdit {
    Add(String),
    Delete(String),
    Update(String),
}

#[derive(Default)]
pub(super) struct CodexPlans {
    by_item: HashMap<String, HashMap<String, CodexEdit>>,
    // Retain digests until turn settlement. A repeated final notification
    // must never be interpreted as a new, completion-only mutation.
    settled: HashMap<String, HashMap<String, CodexEdit>>,
}

fn codex_edit(change: &Value) -> Option<(CodexEdit, Mutation<'_>)> {
    let kind = change["kind"]
        .as_str()
        .or_else(|| change["kind"]["type"].as_str())?;
    let diff = change["diff"].as_str()?;
    let digest = || hash(diff.as_bytes());
    match kind {
        "add" if diff.len() <= FILE_LIMIT => {
            Some((CodexEdit::Add(digest()), Mutation::Create(diff)))
        }
        "delete" if diff.len() <= FILE_LIMIT => {
            Some((CodexEdit::Delete(digest()), Mutation::Delete(diff)))
        }
        "update" if diff.len() <= 2 * FILE_LIMIT => {
            Some((CodexEdit::Update(digest()), Mutation::Patch(diff)))
        }
        _ => None,
    }
}

fn codex_path(turn: &mut Turn, change: &Value) -> Option<String> {
    let source = match change["path"].as_str() {
        Some(raw) => turn.note_touch(raw),
        None => {
            turn.mark_path_evidence_incomplete();
            None
        }
    };
    let kind = &change["kind"];
    let mut moved = false;
    for destination in [kind, change].into_iter().flat_map(|record| {
        ["movePath", "move_path"]
            .into_iter()
            .filter_map(move |key| record.get(key))
    }) {
        match destination {
            Value::Null => continue,
            Value::String(raw) if raw.trim().is_empty() => continue,
            Value::String(raw) => {
                if let Some(path) = turn.note_touch(raw) {
                    turn.skip(path);
                }
            }
            _ => turn.mark_path_evidence_incomplete(),
        }
        moved = true;
    }
    if !moved {
        return source;
    }
    // A single-path snapshot cannot reverse a rename. Both ends still
    // invalidate earlier snapshots, even outside the backup budget.
    if let Some(path) = source {
        turn.skip(path);
    }
    None
}

pub(super) fn codex_changes(turn: &mut Turn, item: &Value, completed: bool) {
    let id = item["id"].as_str().filter(|id| !id.trim().is_empty());
    let key = id.map(|id| format!("codex patch:{id}"));
    let settled = id.and_then(|id| turn.codex_plans.settled.remove(id));
    let repeated = settled.is_some();
    let previous = settled.or_else(|| id.and_then(|id| turn.codex_plans.by_item.remove(id)));
    let check_plan = (completed || repeated) && previous.is_some();
    let mut plan = previous.unwrap_or_default();
    let success = completed && item["status"] == "completed" && !codex_item_failed(item);
    let changes = item["changes"].as_array();
    if changes.is_none() && (item.get("changes").is_some() || !check_plan) {
        turn.mark_path_evidence_incomplete();
    }
    let mut accounted = std::collections::HashSet::new();

    // Keep observing beyond the backup budget. Overflow of the separate
    // evidence budget invalidates path coverage for the entire turn.
    for change in changes.into_iter().flatten() {
        let Some(path) = codex_path(turn, change) else {
            continue;
        };
        let Some(key) = &key else {
            turn.skip(path);
            continue;
        };
        let failed = if completed || repeated {
            !success || final_file_change_failed(change)
        } else {
            codex_item_failed(change)
        };
        if failed {
            turn.skip(path);
            continue;
        }
        let Some((edit, mutation)) = codex_edit(change) else {
            turn.skip(path);
            continue;
        };
        if check_plan {
            // A receipt cannot replace an existing proposal with a different
            // operation or introduce a new path as a late, unplanned write.
            if plan.get(&path) != Some(&edit) || !accounted.insert(path.clone()) {
                turn.skip(path);
            }
        } else if let Some(original) = plan.get(&path) {
            if *original != edit {
                turn.skip(path);
            }
        } else if plan.len() >= PATH_LIMIT {
            turn.skip(path);
        } else {
            // Older servers may send only the completion. A matching
            // reverse diff cannot by itself establish the original ACL.
            turn.prepare(key, &path, mutation);
            plan.insert(path, edit);
        }
    }

    if let (Some(id), Some(key)) = (id, key) {
        if !completed && !repeated {
            turn.codex_plans.by_item.insert(id.to_owned(), plan);
            return;
        }
        // An absent changes list is a status-only receipt. An explicit
        // list (even an empty one) must account for each planned path.
        if check_plan && (!success || item.get("changes").is_some()) {
            for path in plan.keys() {
                if !accounted.contains(path) {
                    turn.skip(path.clone());
                }
            }
        }
        turn.codex_plans.settled.insert(id.to_owned(), plan);
        turn.complete(&key, success);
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
    let mut output_lines = 0;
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
        let range = |index: usize| {
            let length = captures
                .get(index + 1)
                .map_or(Some(1), |value| value.as_str().parse::<usize>().ok())?;
            let start = captures.get(index)?.as_str().parse::<usize>().ok()?;
            Some((start.checked_sub(usize::from(length > 0))?, length))
        };
        let (at, expected) = range(if reverse { 3 } else { 1 })?;
        let (output_at, output_length) = range(if reverse { 1 } else { 3 })?;
        if at < cursor || at > original.len() {
            return None;
        }
        for text in &original[cursor..at] {
            result.push_str(text);
        }
        if output_at != output_lines + (at - cursor) {
            return None;
        }
        output_lines = output_at;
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
                output_lines += 1;
            }
        }
        if expected != cursor - at || output_length != output_lines - output_at {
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
    use super::{codex_changes, PATH_LIMIT};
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
            let path =
                std::env::temp_dir().join(format!("ccgui-codex-tools-{}", uuid::Uuid::new_v4()));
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
    fn failed_duplicate_and_malformed_receipts_cannot_authorize_removal() {
        let ws = Workspace::new();
        for (id, receipt) in [
            ("duplicate", json!({"status":"failed"})),
            ("numeric", json!({"status":"completed", "error":5})),
            ("flag", json!({"status":"completed", "isError":true})),
            (
                "nested",
                json!({"status":"completed","changes":[
                {"path":"nested","diff":"same","kind":"add","success":false}]}),
            ),
        ] {
            let mut turn = ws.turn();
            let start = json!({"id":id,"changes":[{"path":id,"kind":"add","diff":"same"}]});
            codex_changes(&mut turn, &start, false);
            fs::write(ws.0.join(id), "same").unwrap();
            if id == "duplicate" {
                codex_changes(&mut turn, &json!({"id":id,"status":"completed"}), true);
                assert!(turn.files.contains_key(id));
            }
            let mut done = receipt;
            done["id"] = json!(id);
            codex_changes(&mut turn, &done, true);
            assert!(turn.files.is_empty() && turn.skipped.contains(id), "{id}");
        }
    }

    #[test]
    fn a_patch_with_a_false_output_length_cannot_claim_matching_content() {
        assert!(super::apply_patch("old\n", "@@ -1 +1,2 @@\n-old\n+new\n", false).is_none());
        assert!(super::apply_patch("new\n", "@@ -1,2 +1 @@\n-old\n+new\n", true).is_none());
    }

    #[test]
    fn failed_receipts_do_not_own_matching_bytes() {
        let ws = Workspace::new();
        let root = &ws.0;
        let mut turn = ws.turn();
        for (path, mut receipt) in [
            ("a", json!({"status":"completed", "success":false})),
            (
                "b",
                json!({"status":"completed", "error":{"message":"denied"}}),
            ),
            (
                "c",
                json!({"status":"completed", "failure":["interrupted"]}),
            ),
            ("d", json!({"status":"failed"})),
            ("e", json!({"status":"declined"})),
            ("f", json!({"status":"inProgress"})),
        ] {
            let start = json!({
                "id":path, "status":"inProgress",
                "changes":[{"path":path, "kind":"add", "diff":"same"}]
            });
            codex_changes(&mut turn, &start, false);
            fs::write(root.join(path), "same").unwrap();
            receipt["id"] = json!(path);
            if path != "a" {
                receipt["changes"] = start["changes"].clone();
            }
            codex_changes(&mut turn, &receipt, true);
        }
        ws.save(&mut turn, "session", FIRST);

        let plan = preview(&turn.db, root, "codex", "session", root, &anchor(FIRST)).unwrap();
        assert!(plan.files.is_empty(), "{:?}", plan.files);
        assert_eq!(plan.conflicts, ["a", "b", "c", "d", "e", "f"]);
        assert!(plan.incomplete);
    }

    #[test]
    fn contradictory_final_changes_conflict_only_on_the_affected_paths() {
        let ws = Workspace::new();
        let root = &ws.0;
        let mut turn = ws.turn();
        fs::write(root.join("edited"), "old\n").unwrap();
        let start = json!({
            "id":"batch", "status":"inProgress",
            "changes":[
                {"path":"./valid", "kind":"add", "diff":"ok"},
                {"path":"edited", "kind":"update", "diff":"@@ -1 +1 @@\n-old\n+new\n"},
                {"path":"operation", "kind":"add", "diff":"same"},
                {"path":"content", "kind":"add", "diff":"text\n"},
            ]
        });
        codex_changes(&mut turn, &start, false);
        for (path, text) in [
            ("valid", "ok"),
            ("edited", "new\n"),
            ("operation", "same"),
            ("content", "text\n"),
        ] {
            fs::write(root.join(path), text).unwrap();
        }
        let done = json!({
            "id":"batch", "status":"completed", "error":[], "failure":"  ",
            "changes":[
                {"path":"content", "kind":"add", "diff":"text\r\n"},
                {"path":"operation", "kind":"delete", "diff":"same"},
                {"path":"edited", "kind":"update", "diff":"@@ -1 +1 @@\n-other\n+new\n"},
                {"path":root.join("valid"), "kind":{"type":"add"}, "diff":"ok"},
            ]
        });
        codex_changes(&mut turn, &done, true);
        ws.save(&mut turn, "session", FIRST);

        let plan = preview(&turn.db, root, "codex", "session", root, &anchor(FIRST)).unwrap();
        assert_eq!(plan.files, ["valid"]);
        assert_eq!(plan.conflicts, ["content", "edited", "operation"]);
        assert!(plan.incomplete);
        let report = restore(
            &turn.db,
            root,
            "codex",
            "session",
            root,
            &anchor(FIRST),
            &[
                "edited".into(),
                "operation".into(),
                "content".into(),
                "valid".into(),
            ],
        )
        .unwrap();
        assert_eq!(report.reverted, ["valid"]);
        assert_eq!(fs::read(root.join("edited")).unwrap(), b"new\n");
        assert_eq!(fs::read(root.join("operation")).unwrap(), b"same");
        assert_eq!(fs::read(root.join("content")).unwrap(), b"text\n");
    }

    #[test]
    fn late_update_and_deletion_both_require_original_security_evidence() {
        let ws = Workspace::new();
        let root = &ws.0;
        let mut turn = ws.turn();
        fs::write(root.join("edited"), "new\n").unwrap();
        let done = json!({
            "id":"late", "status":"completed", "error":null, "failure":{},
            "changes":[
                {"path":"gone", "kind":"delete", "diff":"原文\r\n"},
                {"path":"edited", "kind":{"type":"update"}, "diff":"@@ -1 +1 @@\n-old\n+new\n"},
            ]
        });
        codex_changes(&mut turn, &done, true);
        assert_eq!(turn.files["edited"].before.as_ref().unwrap().0, b"old\n");
        ws.save(&mut turn, "session", FIRST);
        let plan = preview(&turn.db, root, "codex", "session", root, &anchor(FIRST)).unwrap();
        assert!(plan.files.is_empty());
        assert_eq!(plan.conflicts, ["edited", "gone"]);
        assert!(plan.incomplete);
        let report = restore(
            &turn.db,
            root,
            "codex",
            "session",
            root,
            &anchor(FIRST),
            &plan.conflicts,
        )
        .unwrap();
        assert!(report.reverted.is_empty());
        assert_eq!(report.conflicts, ["edited", "gone"]);
        assert!(!root.join("gone").exists());
        assert_eq!(fs::read(root.join("edited")).unwrap(), b"new\n");
    }

    #[test]
    fn codex_records_touches_beyond_the_backup_limit_including_both_rename_paths() {
        let ws = Workspace::new();
        let mut turn = ws.turn();
        let mut changes = (0..PATH_LIMIT)
            .map(|i| json!({"path":format!("file-{i}"), "kind":"add", "diff":"ok"}))
            .collect::<Vec<_>>();
        changes.push(json!({"path":"./overflow", "kind":"delete", "diff":"late"}));
        changes.push(json!({
            "path":"./source", "kind":{"type":"update", "movePath":ws.0.join("destination")},
            "diff":""
        }));
        let mut item = json!({"id":"batch", "status":"inProgress", "changes":changes});
        codex_changes(&mut turn, &item, false);
        assert_eq!(turn.touched_paths.len(), PATH_LIMIT + 3);
        assert_eq!(
            turn.pending.values().map(Vec::len).sum::<usize>(),
            PATH_LIMIT
        );
        assert!(turn.path_evidence_complete);
        for path in ["overflow", "source", "destination"] {
            assert!(turn.touched_paths.contains(path));
        }
        for i in 0..PATH_LIMIT {
            fs::write(ws.0.join(format!("file-{i}")), "ok").unwrap();
        }
        item["status"] = json!("completed");
        let changes = item["changes"].as_array_mut().unwrap();
        changes.reverse();
        changes.push(json!({"path":"unplanned", "kind":"delete", "diff":"late"}));
        codex_changes(&mut turn, &item, true);
        assert_eq!(turn.files.len(), PATH_LIMIT);
        assert!(turn.touched_paths.contains("unplanned"));
        assert!(turn.path_evidence_complete);
        assert!(turn.incomplete);
    }

    #[test]
    fn missing_path_does_not_hide_known_touches_or_grant_ownership() {
        let ws = Workspace::new();
        let mut turn = ws.turn();
        let item = json!({
            "status":"completed",
            "changes":[
                {"kind":{"type":"update", "move_path":"destination"}, "diff":""},
                {"path":"orphan", "kind":"delete", "diff":"late"},
            ]
        });
        codex_changes(&mut turn, &item, true);
        assert!(turn.touched_paths.contains("destination"));
        assert!(turn.touched_paths.contains("orphan"));
        assert!(!turn.path_evidence_complete);
        assert!(turn.files.is_empty());
        assert!(turn.incomplete);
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
        let approved = preview(
            &first.db,
            root,
            "codex",
            "first-session",
            root,
            &anchor(FIRST),
        )
        .unwrap();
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

        let second_plan = preview(
            &second.db,
            root,
            "codex",
            "second-session",
            root,
            &anchor(SECOND),
        )
        .unwrap();
        assert!(second_plan.files.is_empty());
        assert_eq!(second_plan.conflicts, ["list.txt", "renamed.txt"]);
        assert!(second_plan.incomplete);

        let stale = preview(
            &first.db,
            root,
            "codex",
            "first-session",
            root,
            &anchor(FIRST),
        )
        .unwrap();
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
