use super::*;
use crate::engine::EngineEvent;
use serde_json::json;

mod cross_cli;

const PROMPT: &str = "继续";
const FIRST: &str = "2025-12-10T10:00:00Z";
const SECOND: &str = "2025-12-10T10:03:00Z";

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("ccgui-targeted-undo-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(path.join(".github")).unwrap();
        Self(dunce::canonicalize(path).unwrap())
    }

    fn turn(&self) -> Turn {
        let db = Arc::new(Db::open_at(&self.0.join("undo.db")).unwrap());
        let id = uuid::Uuid::new_v4().to_string();
        Turn::new(&db, "claude", &self.0, None, PROMPT, &id)
    }

    fn append_transcript(&self, db: &Db, engine: &str, session: &str, rows: &[serde_json::Value]) {
        let path = self.0.join(format!("{session}.jsonl"));
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        for row in rows {
            writeln!(file, "{row}").unwrap();
        }
        db.0.lock().execute(
            "INSERT OR IGNORE INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms)
             VALUES (?1, ?2, ?3, ?4, 0, 0)",
            rusqlite::params![engine, session, self.0.to_str().unwrap(), path.to_str().unwrap()],
        ).unwrap();
    }

    fn save(&self, turn: &mut Turn, session: &str, timestamp: &str) {
        turn.started_at_ms = history::parse_ts_ms_str(timestamp).unwrap();
        let rows = if let Some(id) = &turn.codex_turn_id {
            vec![
                json!({"type":"event_msg", "payload":{"type":"task_started","turn_id":id}}),
                json!({"type":"response_item","timestamp":timestamp,"payload":{
                    "type":"message","role":"user","content":[{"type":"input_text","text":PROMPT}]
                }}),
                json!({"type":"event_msg", "payload":{"type":"task_complete","turn_id":id}}),
            ]
        } else {
            let calls: Vec<_> = turn
                .tool_call_ids
                .iter()
                .map(|id| json!({"type":"tool_use","id":id,"name":"Write","input":{}}))
                .collect();
            vec![
                claude_prompt(timestamp),
                json!({"type":"assistant","message":{"role":"assistant","content":calls}}),
            ]
        };
        self.append_transcript(&turn.db, &turn.engine, session, &rows);
        persistence::save(turn, session, &self.0).unwrap();
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn claude_prompt(timestamp: &str) -> serde_json::Value {
    json!({"type":"user","timestamp":timestamp,"message":{"role":"user","content":PROMPT}})
}

fn anchor(timestamp: &str) -> SnapshotAnchor {
    SnapshotAnchor {
        user_text_sha256: text_sha256_hex(PROMPT),
        transcript_timestamp: Some(timestamp.into()),
        live_turn_id: None,
    }
}

fn write(turn: &mut Turn, root: &Path, path: &str, text: &str) {
    let args = json!({"file_path": path, "content": text});
    let id = uuid::Uuid::new_v4().to_string();
    let start = crate::engine::tool_call_message_with_id("Write", Some(&args), Some(&id));
    tools::observe(turn, &start);
    fs::write(root.join(path), text).unwrap();
    let done = crate::engine::tool_result_patch_with_id(
        "Write",
        Some(&json!({"status":"completed"})),
        Some(&id),
    );
    tools::observe(turn, &done);
}

#[test]
fn only_verified_tool_paths_are_restored_including_hidden_and_ignored_files() {
    let ws = Workspace::new();
    let root = &ws.0;
    let mut turn = ws.turn();
    fs::write(root.join(".gitignore"), "secret.log\n").unwrap();
    fs::write(root.join("secret.log"), "keep me").unwrap();
    fs::write(root.join(".draft"), "before").unwrap();
    fs::write(root.join("manual.txt"), "before").unwrap();
    write(&mut turn, root, ".gitignore", "");
    write(&mut turn, root, ".draft", "changed");
    write(&mut turn, root, ".github/new.yml", "new");
    fs::write(root.join("manual.txt"), "human change").unwrap();
    fs::write(root.join("sibling.txt"), "new elsewhere").unwrap();
    ws.save(&mut turn, "session", FIRST);
    let plan = preview(&turn.db, root, "claude", "session", root, &anchor(FIRST)).unwrap();
    assert_eq!(plan.files, [".draft", ".github/new.yml", ".gitignore"]);
    assert!(plan.conflicts.is_empty());
    let report = restore(
        &turn.db,
        root,
        "claude",
        "session",
        root,
        &anchor(FIRST),
        &plan.files,
    )
    .unwrap();
    assert_eq!(report.reverted, plan.files);
    assert_eq!(fs::read(root.join(".gitignore")).unwrap(), b"secret.log\n");
    assert_eq!(fs::read(root.join(".draft")).unwrap(), b"before");
    assert_eq!(fs::read(root.join("secret.log")).unwrap(), b"keep me");
    assert_eq!(fs::read(root.join("manual.txt")).unwrap(), b"human change");
    assert_eq!(
        fs::read(root.join("sibling.txt")).unwrap(),
        b"new elsewhere"
    );
    assert!(!root.join(".github/new.yml").exists());
}

#[test]
fn conflicts_are_rechecked_after_preview_and_later_turns_are_untouched() {
    let ws = Workspace::new();
    let root = &ws.0;
    let mut first = ws.turn();
    fs::write(root.join("later.txt"), "before").unwrap();
    write(&mut first, root, "later.txt", "first");
    write(&mut first, root, "human.txt", "first");
    let args = json!({"path":"removed.txt"});
    fs::write(root.join("removed.txt"), "seed").unwrap();
    tools::observe(
        &mut first,
        &crate::engine::tool_call_message("delete_file", Some(&args)),
    );
    fs::remove_file(root.join("removed.txt")).unwrap();
    tools::observe(
        &mut first,
        &crate::engine::tool_result_patch("delete_file", Some(&json!({}))),
    );
    ws.save(&mut first, "session", FIRST);
    let mut second = ws.turn();
    write(&mut second, root, "later.txt", "second");
    write(&mut second, root, "unrelated.txt", "second turn");
    ws.save(&mut second, "session", SECOND);

    let plan = preview(&first.db, root, "claude", "session", root, &anchor(FIRST)).unwrap();
    assert_eq!(plan.files, ["human.txt", "removed.txt"]);
    assert_eq!(plan.conflicts, ["later.txt"]);
    fs::write(root.join("human.txt"), "manual now").unwrap();
    let report = restore(
        &first.db,
        root,
        "claude",
        "session",
        root,
        &anchor(FIRST),
        &plan.files,
    )
    .unwrap();
    assert_eq!(report.reverted, ["removed.txt"]);
    assert_eq!(report.conflicts, ["human.txt"]);
    assert_eq!(fs::read(root.join("removed.txt")).unwrap(), b"seed");
    assert_eq!(
        fs::read(root.join("unrelated.txt")).unwrap(),
        b"second turn"
    );
    assert_eq!(fs::read(root.join("later.txt")).unwrap(), b"second");
    assert_eq!(fs::read(root.join("human.txt")).unwrap(), b"manual now");
}

#[test]
fn sibling_running_in_the_workspace_is_warned_about_and_its_target_is_skipped() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    write(&mut turn, &ws.0, ".draft", "first");
    ws.save(&mut turn, "source", FIRST);
    let sibling = uuid::Uuid::new_v4().to_string();
    start(
        &turn.db,
        &sibling,
        "omp",
        &ws.0,
        Some("sibling"),
        "different",
        &sibling,
    );
    observe(
        &sibling,
        &crate::engine::tool_call_message(
            "Write",
            Some(&json!({"path":".draft", "content":"second"})),
        ),
    );
    let plan = preview(&turn.db, &ws.0, "claude", "source", &ws.0, &anchor(FIRST)).unwrap();
    discard(&sibling);
    assert!(plan.other_running);
    assert!(plan.files.is_empty());
    assert_eq!(plan.conflicts, [".draft"]);
}

#[test]
fn plain_turn_never_resolves_or_reads_the_workspace_at_launch() {
    let ws = Workspace::new();
    let db = Arc::new(Db::open_at(&ws.0.join("undo.db")).unwrap());
    let id = uuid::Uuid::new_v4().to_string();
    start(&db, &id, "claude", &ws.0, None, "question only", &id);
    observe(
        &id,
        &crate::engine::tool_call_message("Read", Some(&json!({"path":".draft"}))),
    );
    observe(&id, &EngineEvent::Delta("answer".into()));
    let active = RUNS.lock().remove(&id).unwrap();
    let turn = active.lock();
    assert!(turn.root.get().is_none());
    assert!(turn.files.is_empty() && turn.pending.is_empty());
}

#[test]
fn codex_native_patch_can_supply_before_image_even_after_the_edit() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    turn.engine = "codex".into();
    fs::write(ws.0.join(".draft"), "user setting\nnew\n").unwrap();
    let item = json!({
        "id":"patch-1", "status":"completed",
        "changes":[{"path":".draft","kind":{"type":"update","movePath":null},"diff":"@@ -2 +2 @@\n-old\n+new\n"}]
    });
    tools::codex_changes(&mut turn, &item, true);
    let state = turn.files.get(".draft").unwrap();
    assert_eq!(state.before.as_ref().unwrap().0, b"user setting\nold\n");
}

#[test]
fn codex_add_diff_is_plain_file_content() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    turn.engine = "codex".into();
    turn.codex_turn_id = Some("native-turn-1".into());
    let item = json!({
        "id":"patch-add", "status":"completed",
        "changes":[{"path":"new.txt","kind":{"type":"add"},"diff":"hello"}]
    });
    tools::codex_changes(&mut turn, &item, false);
    let path = ws.0.join("new.txt");
    fs::write(&path, b"hello").unwrap();
    tools::codex_changes(&mut turn, &item, true);
    ws.save(&mut turn, "session", FIRST);
    let plan = preview(&turn.db, &ws.0, "codex", "session", &ws.0, &anchor(FIRST)).unwrap();
    assert_eq!(plan.files, ["new.txt"]);
    assert_eq!(fs::read(&path).unwrap(), b"hello");
    let report = restore(
        &turn.db,
        &ws.0,
        "codex",
        "session",
        &ws.0,
        &anchor(FIRST),
        &plan.files,
    )
    .unwrap();
    assert_eq!(report.reverted, ["new.txt"]);
    assert!(!path.exists());
}

#[test]
fn late_codex_delete_without_security_evidence_is_a_conflict() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    turn.engine = "codex".into();
    turn.codex_turn_id = Some("native-turn-1".into());
    let item = json!({
        "id":"patch-delete", "status":"completed",
        "changes":[{"path":"list.txt","kind":{"type":"delete"},"diff":"- milk\r\n- 面包"}]
    });
    tools::codex_changes(&mut turn, &item, true);
    ws.save(&mut turn, "source", FIRST);
    assert_blocked(&ws, &turn, &["list.txt".into()]);
    assert!(!ws.0.join("list.txt").exists());
}

#[cfg(unix)]
#[test]
fn unsupported_special_modes_never_publish_bytes() {
    use std::os::unix::fs::PermissionsExt;
    let ws = Workspace::new();
    assert!(restore_file(
        &ws.0,
        "restored",
        Some((b"contents".to_vec(), 0o4751)),
        None
    )
    .is_err());
    assert!(!ws.0.join("restored").exists());
    let mut turn = ws.turn();
    let file = ws.0.join("note");
    fs::write(&file, "before").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o4751)).unwrap();
    observed_delete(&mut turn, "note", "before");
    write(&mut turn, &ws.0, "note", "after");
    let mode = permission_mode(&fs::metadata(&file).unwrap());
    ws.save(&mut turn, "source", FIRST);
    assert_blocked(&ws, &turn, &["note".into()]);
    assert_eq!(fs::read(&file).unwrap(), b"after");
    assert_eq!(permission_mode(&fs::metadata(file).unwrap()), mode);
}

#[cfg(unix)]
#[test]
fn delete_recreate_intersects_original_and_current_effective_modes() {
    use std::os::unix::fs::PermissionsExt;
    for (original, new_mode) in [(0o600, Some(0o644)), (0o644, Some(0o600)), (0o600, None)] {
        let ws = Workspace::new();
        let mut turn = ws.turn();
        let path = ws.0.join("note");
        fs::write(&path, "private").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(original)).unwrap();
        observed_delete(&mut turn, "note", "private");
        if let Some(mode) = new_mode {
            let mut add = json!({"id":"recreate","status":"inProgress",
                "changes":[{"path":"note","kind":"add","diff":"public"}]});
            tools::codex_changes(&mut turn, &add, false);
            fs::write(&path, "public").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            add["status"] = json!("completed");
            tools::codex_changes(&mut turn, &add, true);
        }
        ws.save(&mut turn, "source", FIRST);
        let plan = preview_source(&ws, &turn);
        assert_eq!(plan.files, ["note"]);
        let report = restore(
            &turn.db,
            &ws.0,
            "codex",
            "source",
            &ws.0,
            &anchor(FIRST),
            &plan.files,
        )
        .unwrap();
        assert_eq!(report.reverted, ["note"]);
        assert_eq!(fs::read(&path).unwrap(), b"private");
        assert_eq!(permission_mode(&fs::metadata(path).unwrap()), 0o600);
    }
}

#[test]
fn insensitive_equivalence_includes_normalization_and_full_case_mappings() {
    for (left, right) in [
        ("CAFÉ.TXT", "cafe\u{0301}.txt"),
        ("κόσμος", "ΚΌΣΜΟΣ"),
        ("Straße", "STRASSE"),
    ] {
        assert_eq!(folded(left), folded(right));
    }
}

#[test]
fn case_alias_writes_in_one_turn_coalesce_to_initial_before_image() {
    let ws = Workspace::new();
    let root = &ws.0;
    fs::write(root.join("list.txt"), "initial\n").unwrap();
    if !root.join("LIST.txt").exists() {
        return;
    }
    let mut turn = ws.turn();
    write(&mut turn, root, "list.txt", "middle\n");
    write(&mut turn, root, "LIST.txt", "final\n");
    ws.save(&mut turn, "session", FIRST);
    let plan = preview(&turn.db, root, "claude", "session", root, &anchor(FIRST)).unwrap();
    assert_eq!(plan.files, ["list.txt"]);
    assert!(plan.conflicts.is_empty());
    let report = restore(
        &turn.db,
        root,
        "claude",
        "session",
        root,
        &anchor(FIRST),
        &plan.files,
    )
    .unwrap();
    assert_eq!(report.reverted, ["list.txt"]);
    assert!(report.conflicts.is_empty());
    assert_eq!(fs::read(root.join("list.txt")).unwrap(), b"initial\n");
    assert_eq!(fs::read(root.join("LIST.txt")).unwrap(), b"initial\n");
}

#[cfg(unix)]
#[test]
fn permission_only_changes_conflict_in_preview_and_restore() {
    use std::os::unix::fs::PermissionsExt;

    let ws = Workspace::new();
    let mut turn = ws.turn();
    let early = ws.0.join("early.txt");
    let late = ws.0.join("late.txt");
    for path in [&early, &late] {
        fs::write(path, "before").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        write(
            &mut turn,
            &ws.0,
            path.file_name().unwrap().to_str().unwrap(),
            "after",
        );
    }
    ws.save(&mut turn, "session", FIRST);
    let tighten = |path: &Path| {
        let modified = fs::metadata(path).unwrap().modified().unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), modified);
    };
    tighten(&early);
    let plan = preview(&turn.db, &ws.0, "claude", "session", &ws.0, &anchor(FIRST)).unwrap();
    assert_eq!(plan.conflicts, ["early.txt"]);
    assert_eq!(plan.files, ["late.txt"]);
    tighten(&late);
    let report = restore(
        &turn.db,
        &ws.0,
        "claude",
        "session",
        &ws.0,
        &anchor(FIRST),
        &plan.files,
    )
    .unwrap();
    assert_eq!(report.conflicts, ["late.txt"]);
    assert!(report.reverted.is_empty());
    for path in [&early, &late] {
        assert_eq!(fs::read(path).unwrap(), b"after");
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn earlier_delete_conflicts_with_later_delete_in_preview_and_confirmation() {
    for later_session in ["session", "another-session"] {
        let ws = Workspace::new();
        let mut first = ws.turn();
        first.engine = "codex".into();
        first.codex_turn_id = Some("delete-first".into());
        let delete = |turn: &mut Turn, bytes: &str| {
            fs::write(ws.0.join("list.txt"), bytes).unwrap();
            observed_delete(turn, "list.txt", bytes);
        };
        delete(&mut first, "first version\n");
        ws.save(&mut first, "session", FIRST);
        let approved =
            preview(&first.db, &ws.0, "codex", "session", &ws.0, &anchor(FIRST)).unwrap();
        assert_eq!(approved.files, ["list.txt"]);
        let mut second = ws.turn();
        second.engine = "codex".into();
        second.codex_turn_id = Some("delete-second".into());
        delete(&mut second, "second version\n");
        ws.save(&mut second, later_session, SECOND);
        let stale = preview(&first.db, &ws.0, "codex", "session", &ws.0, &anchor(FIRST)).unwrap();
        assert!(stale.files.is_empty());
        assert_eq!(stale.conflicts, ["list.txt"]);
        let report = restore(
            &first.db,
            &ws.0,
            "codex",
            "session",
            &ws.0,
            &anchor(FIRST),
            &approved.files,
        )
        .unwrap();
        assert!(report.reverted.is_empty());
        assert_eq!(report.conflicts, ["list.txt"]);
        assert!(!ws.0.join("list.txt").exists());
        let latest = preview(
            &second.db,
            &ws.0,
            "codex",
            later_session,
            &ws.0,
            &anchor(SECOND),
        )
        .unwrap();
        assert_eq!(latest.files, ["list.txt"]);
        let report = restore(
            &second.db,
            &ws.0,
            "codex",
            later_session,
            &ws.0,
            &anchor(SECOND),
            &latest.files,
        )
        .unwrap();
        assert_eq!(report.reverted, ["list.txt"]);
        assert_eq!(
            fs::read(ws.0.join("list.txt")).unwrap(),
            b"second version\n"
        );
    }
}

#[test]
fn ambiguous_codex_turn_still_invalidates_an_earlier_delete_snapshot() {
    let ws = Workspace::new();
    let mut first = ws.turn();
    first.engine = "codex".into();
    first.codex_turn_id = Some("delete-first".into());
    let deletion = |turn: &mut Turn, id: &str, bytes: &str| {
        let item = json!({"id":id,"status":"completed",
            "changes":[{"path":"list.txt","kind":{"type":"delete"},"diff":bytes}]});
        tools::codex_changes(turn, &item, true);
    };
    fs::write(ws.0.join("list.txt"), "v1\n").unwrap();
    observed_delete(&mut first, "list.txt", "v1\n");
    ws.save(&mut first, "first-session", FIRST);
    let approved = preview(
        &first.db,
        &ws.0,
        "codex",
        "first-session",
        &ws.0,
        &anchor(FIRST),
    )
    .unwrap();
    assert_eq!(approved.files, ["list.txt"]);

    fs::write(ws.0.join("list.txt"), "v2\n").unwrap();
    let mut second = ws.turn();
    second.engine = "codex".into();
    second.codex_turn_id = Some("delete-second".into());
    deletion(&mut second, "delete-second", "v2\n");
    // Two user entries in this native run make transcript attribution ambiguous.
    ws.append_transcript(&second.db, "codex", "second-session", &[
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"delete-second"}}),
        json!({"type":"response_item","timestamp":SECOND,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":PROMPT}]}}),
        json!({"type":"response_item","timestamp":SECOND,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":PROMPT}]}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"delete-second"}}),
    ]);
    fs::remove_file(ws.0.join("list.txt")).unwrap();
    persistence::save(&second, "second-session", &ws.0).unwrap();
    let stale = preview(
        &first.db,
        &ws.0,
        "codex",
        "first-session",
        &ws.0,
        &anchor(FIRST),
    )
    .unwrap();
    assert!(stale.files.is_empty());
    assert_eq!(stale.conflicts, ["list.txt"]);
    let report = restore(
        &first.db,
        &ws.0,
        "codex",
        "first-session",
        &ws.0,
        &anchor(FIRST),
        &approved.files,
    )
    .unwrap();
    assert!(report.reverted.is_empty());
    assert_eq!(report.conflicts, ["list.txt"]);
    assert!(!ws.0.join("list.txt").exists());
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn canonical_unicode_variant_later_delete_conflicts_with_earlier_preview_and_restore() {
    let ws = Workspace::new();
    let mut first = ws.turn();
    first.engine = "codex".into();
    first.codex_turn_id = Some("delete-first".into());
    fs::write(ws.0.join("café.txt"), "v1\n").unwrap();
    observed_delete(&mut first, "café.txt", "v1\n");
    ws.save(&mut first, "first-session", FIRST);
    let approved = preview(
        &first.db,
        &ws.0,
        "codex",
        "first-session",
        &ws.0,
        &anchor(FIRST),
    )
    .unwrap();
    assert_eq!(approved.files, ["caf\u{00e9}.txt"]);
    fs::write(ws.0.join("café.txt"), "v2\n").unwrap();
    let mut second = ws.turn();
    second.engine = "codex".into();
    second.codex_turn_id = Some("delete-second".into());
    let item = json!({"id":"delete-second","status":"completed",
        "changes":[{"path":"cafe\u{0301}.txt","kind":{"type":"delete"},"diff":"v2\n"}]});
    tools::codex_changes(&mut second, &item, true);
    ws.save(&mut second, "second-session", SECOND);
    fs::remove_file(ws.0.join("café.txt")).unwrap();
    let stale = preview(
        &first.db,
        &ws.0,
        "codex",
        "first-session",
        &ws.0,
        &anchor(FIRST),
    )
    .unwrap();
    assert!(stale.files.is_empty());
    assert_eq!(stale.conflicts, ["caf\u{00e9}.txt"]);
    let report = restore(
        &first.db,
        &ws.0,
        "codex",
        "first-session",
        &ws.0,
        &anchor(FIRST),
        &approved.files,
    )
    .unwrap();
    assert!(report.reverted.is_empty());
    assert_eq!(report.conflicts, ["caf\u{00e9}.txt"]);
    assert!(!ws.0.join("café.txt").exists());
}

#[test]
fn a_result_that_does_not_match_the_expected_write_is_skipped() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    fs::write(ws.0.join("file"), "before").unwrap();
    tools::observe(
        &mut turn,
        &crate::engine::tool_call_message(
            "Write",
            Some(&json!({"path":"file","content":"expected"})),
        ),
    );
    fs::write(ws.0.join("file"), "manual during the tool").unwrap();
    tools::observe(
        &mut turn,
        &crate::engine::tool_result_patch("Write", Some(&json!({}))),
    );
    assert!(turn.files.is_empty());
    assert!(turn.skipped.contains("file"));
}

#[test]
fn a_terminal_repeat_cannot_restore_an_earlier_desktop_turn() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    write(&mut turn, &ws.0, "note.txt", "created in the desktop turn");
    ws.save(&mut turn, "assigned", FIRST);
    // The terminal continues the same session with the same prompt but
    // generates no writes and has no row in the snapshot database.
    ws.append_transcript(&turn.db, "claude", "assigned", &[claude_prompt(SECOND)]);
    let latest = preview(
        &turn.db,
        &ws.0,
        "claude",
        "assigned",
        &ws.0,
        &anchor(SECOND),
    )
    .unwrap();
    assert!(!latest.available && latest.files.is_empty());
    let report = restore(
        &turn.db,
        &ws.0,
        "claude",
        "assigned",
        &ws.0,
        &anchor(SECOND),
        &["note.txt".into()],
    )
    .unwrap();
    assert!(report.reverted.is_empty());
    assert_eq!(report.conflicts, ["note.txt"]);
    assert_eq!(
        fs::read(ws.0.join("note.txt")).unwrap(),
        b"created in the desktop turn"
    );
    assert_eq!(
        preview(&turn.db, &ws.0, "claude", "assigned", &ws.0, &anchor(FIRST))
            .unwrap()
            .files,
        ["note.txt"]
    );
    let live_anchor = SnapshotAnchor {
        transcript_timestamp: None,
        live_turn_id: Some(turn.live_turn_id.clone()),
        ..anchor(FIRST)
    };
    assert_eq!(
        preview(&turn.db, &ws.0, "claude", "assigned", &ws.0, &live_anchor)
            .unwrap()
            .files,
        ["note.txt"]
    );
}

#[test]
fn expired_rows_and_their_blobs_are_pruned() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    fs::write(ws.0.join("file"), "seed").unwrap();
    write(&mut turn, &ws.0, "file", "modified");
    ws.save(&mut turn, "session", FIRST);
    let dir = ws.0.join("turn-snapshot-blobs");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    turn.db
        .0
        .lock()
        .execute("UPDATE turn_snapshots SET created_at = 0", [])
        .unwrap();
    persistence::prune(&turn.db, &ws.0).unwrap();
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    assert!(
        !preview(&turn.db, &ws.0, "claude", "session", &ws.0, &anchor(FIRST))
            .unwrap()
            .available
    );
}

#[test]
fn codex_add_of_identical_existing_file_conflicts_and_preserves_bytes() {
    let ws = Workspace::new();
    fs::write(ws.0.join("note.txt"), b"hello\n").unwrap();
    let mut turn = ws.turn();
    turn.engine = "codex".into();
    turn.codex_turn_id = Some("native-turn-1".into());
    let item = json!({"id":"existing-add", "status":"completed",
        "changes":[{"path":"note.txt","kind":{"type":"add"},"diff":"hello\n"}]});
    tools::codex_changes(&mut turn, &item, true);
    ws.save(&mut turn, "session", FIRST);
    let plan = preview(&turn.db, &ws.0, "codex", "session", &ws.0, &anchor(FIRST)).unwrap();
    assert!(plan.files.is_empty());
    assert!(plan.conflicts.contains(&"note.txt".to_owned()));
    let report = restore(
        &turn.db,
        &ws.0,
        "codex",
        "session",
        &ws.0,
        &anchor(FIRST),
        &["note.txt".into()],
    )
    .unwrap();
    assert!(report.reverted.is_empty());
    assert_eq!(fs::read(ws.0.join("note.txt")).unwrap(), b"hello\n");
}

fn codex_delete(turn: &mut Turn, path: &str, contents: &str) {
    fs::write(turn.workspace.join(path), contents).unwrap();
    observed_delete(turn, path, contents);
}

fn preview_source(ws: &Workspace, turn: &Turn) -> UndoPreview {
    preview(
        &turn.db,
        &ws.0,
        &turn.engine,
        "source",
        &ws.0,
        &anchor(FIRST),
    )
    .unwrap()
}

fn assert_blocked(ws: &Workspace, turn: &Turn, approved: &[String]) {
    assert!(!approved.is_empty());
    let plan = preview_source(ws, turn);
    assert!(plan.available);
    assert!(plan.files.is_empty());
    assert_eq!(plan.conflicts, approved);
    let report = restore(
        &turn.db,
        &ws.0,
        &turn.engine,
        "source",
        &ws.0,
        &anchor(FIRST),
        approved,
    )
    .unwrap();
    assert!(report.reverted.is_empty());
    assert_eq!(report.conflicts, approved);
}

#[test]
fn rename_of_reconstructed_v2_blocks_v1_while_active_and_after_persistence() {
    let ws = Workspace::new();
    let mut first = ws.turn();
    codex_delete(&mut first, "list.txt", "v1");
    ws.save(&mut first, "source", FIRST);
    let approved = preview_source(&ws, &first).files;
    assert_eq!(approved, ["list.txt"]);

    let id = uuid::Uuid::new_v4().to_string();
    start(&first.db, &id, "codex", &ws.0, None, PROMPT, &id);
    identify_codex_turn(&id, &id);
    fs::write(ws.0.join("list.txt"), "v2").unwrap();
    fs::rename(ws.0.join("list.txt"), ws.0.join("moved.txt")).unwrap();
    let item = json!({
        "id": "move", "status": "completed",
        "changes": [{"path": "./list.txt", "kind": {"type": "update", "movePath": "moved.txt"}, "diff": ""}]
    });
    codex_changes(&id, &item, true);
    assert_blocked(&ws, &first, &approved);
    // No session id yet. Settlement must not create a gap before persistence.
    finish(&id, false);
    assert_blocked(&ws, &first, &approved);
    let active = active_turn(&id).unwrap();
    ws.save(&mut active.lock(), "renamer", SECOND);
    discard(&id);
    assert_blocked(&ws, &first, &approved);
    assert!(!ws.0.join("list.txt").exists());
    assert_eq!(fs::read(ws.0.join("moved.txt")).unwrap(), b"v2");
}

#[test]
fn overlapping_deletes_cannot_be_ordered_by_start_or_persistence() {
    let ws = Workspace::new();
    let mut early = ws.turn();
    let mut selected = ws.turn();
    codex_delete(&mut selected, "list.txt", "v1");
    fs::write(ws.0.join("list.txt"), "v2").unwrap();
    fs::remove_file(ws.0.join("list.txt")).unwrap();
    codex_delete(&mut early, "list.txt", "v2");
    // The later mutation both started and was saved first.
    ws.save(&mut early, "early", FIRST);
    ws.save(&mut selected, "source", SECOND);
    for (turn, session, timestamp) in [(&selected, "source", SECOND), (&early, "early", FIRST)] {
        let key = anchor(timestamp);
        let plan = preview(&turn.db, &ws.0, "codex", session, &ws.0, &key).unwrap();
        assert!(plan.files.is_empty());
        assert_eq!(plan.conflicts, ["list.txt"]);
        let report = restore(
            &turn.db,
            &ws.0,
            "codex",
            session,
            &ws.0,
            &key,
            &["list.txt".into()],
        )
        .unwrap();
        assert!(report.reverted.is_empty());
        assert_eq!(report.conflicts, ["list.txt"]);
    }
    assert!(!ws.0.join("list.txt").exists());
}

#[test]
fn path_65_blocks_an_approved_delete_even_when_the_backup_budget_is_full() {
    let ws = Workspace::new();
    let mut first = ws.turn();
    codex_delete(&mut first, "overflow", "v1");
    ws.save(&mut first, "source", FIRST);
    let approved = preview_source(&ws, &first).files;
    assert_eq!(approved, ["overflow"]);

    let id = uuid::Uuid::new_v4().to_string();
    start(&first.db, &id, "codex", &ws.0, Some("batch"), PROMPT, &id);
    identify_codex_turn(&id, &id);
    let changes: Vec<_> = (0..PATH_LIMIT)
        .map(|i| json!({"path":format!("file-{i}"), "kind":"delete", "diff":"before"}))
        .chain([json!({"path":"./overflow", "kind":"delete", "diff":"v2"})])
        .collect();
    for i in 0..PATH_LIMIT {
        fs::write(ws.0.join(format!("file-{i}")), "before").unwrap();
    }
    let mut batch = json!({"id":"batch", "status":"inProgress", "changes":changes});
    codex_changes(&id, &batch, false);
    for i in 0..PATH_LIMIT {
        fs::remove_file(ws.0.join(format!("file-{i}"))).unwrap();
    }
    batch["status"] = json!("completed");
    codex_changes(&id, &batch, true);
    assert_blocked(&ws, &first, &approved);
    {
        let active = active_turn(&id).unwrap();
        let mut batch = active.lock();
        assert_eq!(batch.files.len(), PATH_LIMIT);
        assert_eq!(batch.touched_paths.len(), PATH_LIMIT + 1);
        assert!(batch.path_evidence_complete);
        ws.save(&mut batch, "batch", SECOND);
    }
    discard(&id);
    assert_blocked(&ws, &first, &approved);
    let batch = preview(&first.db, &ws.0, "codex", "batch", &ws.0, &anchor(SECOND)).unwrap();
    assert_eq!(batch.files.len(), PATH_LIMIT);
    assert_eq!(batch.conflicts, ["overflow"]);
    assert!(!ws.0.join("overflow").exists());
}

#[test]
fn round_trip_write_with_an_identical_stamp_still_invalidates_preview() {
    let ws = Workspace::new();
    let mut first = ws.turn();
    let path = ws.0.join("note");
    write(&mut first, &ws.0, "note", "after");
    ws.save(&mut first, "source", FIRST);
    let approved = preview_source(&ws, &first).files;
    assert_eq!(approved, ["note"]);
    let stamp = first.files["note"].after.as_ref().unwrap();

    let mut later = ws.turn();
    write(&mut later, &ws.0, "note", "temporary");
    write(&mut later, &ws.0, "note", "after");
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(stamp.modified)
        .unwrap();
    assert!(stamp_matches(&ws.0, "note", Some(stamp)));
    // The net change is empty, so the manifest contains no reversible file.
    ws.save(&mut later, "later", SECOND);
    assert_blocked(&ws, &first, &approved);
    assert_eq!(fs::read(path).unwrap(), b"after");
}

#[test]
fn unknown_path_blocks_preview_and_confirmation_while_active_and_when_saved() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    write(&mut turn, &ws.0, "owned", "after");
    ws.save(&mut turn, "source", FIRST);
    let approved = preview_source(&ws, &turn).files;
    assert_eq!(approved, ["owned"]);

    let id = uuid::Uuid::new_v4().to_string();
    start(&turn.db, &id, "codex", &ws.0, None, PROMPT, &id);
    let active = active_turn(&id).unwrap();
    assert!(active.lock().note_touch("../unknown").is_none());
    assert_blocked(&ws, &turn, &approved);
    // Even an unattributed turn with no recoverable files is evidence.
    persistence::save(&active.lock(), "", &ws.0).unwrap();
    discard(&id);
    assert_blocked(&ws, &turn, &approved);
    assert!(preview_source(&ws, &turn).incomplete);
    assert_eq!(fs::read(ws.0.join("owned")).unwrap(), b"after");
}

#[test]
fn incomplete_selected_turn_cannot_restore_its_own_verified_files() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    write(&mut turn, &ws.0, "owned", "after");
    turn.mark_path_evidence_incomplete();
    ws.save(&mut turn, "source", FIRST);
    assert_blocked(&ws, &turn, &["owned".into()]);
    assert!(preview_source(&ws, &turn).incomplete);
    assert_eq!(fs::read(ws.0.join("owned")).unwrap(), b"after");
}

#[test]
fn legacy_order_is_unknown_only_for_affected_paths_unless_the_list_was_truncated() {
    let ws = Workspace::new();
    let mut legacy = ws.turn();
    codex_delete(&mut legacy, "overlap", "v1");
    ws.save(&mut legacy, "legacy", FIRST);
    legacy.db.0.lock().execute(
        "UPDATE turn_snapshots SET manifest_json=json_remove(manifest_json,
            '$.completed_revision', '$.completed_before_start', '$.path_evidence_complete', '$.touched_paths')",
        [],
    ).unwrap();
    let mut selected = ws.turn();
    codex_delete(&mut selected, "overlap", "v2");
    write(&mut selected, &ws.0, "independent", "after");
    ws.save(&mut selected, "source", FIRST);
    let plan = preview_source(&ws, &selected);
    assert_eq!(plan.files, ["independent"]);
    assert_eq!(plan.conflicts, ["overlap"]);
    selected.db.0.lock().execute(
        "UPDATE turn_snapshots SET manifest_json=json_set(manifest_json, '$.incomplete', json('true'))
         WHERE json_extract(manifest_json, '$.live_turn_id')=?1",
        [&legacy.live_turn_id],
    ).unwrap();
    assert_blocked(&ws, &selected, &["independent".into(), "overlap".into()]);
    assert_eq!(fs::read(ws.0.join("independent")).unwrap(), b"after");
    assert!(!ws.0.join("overlap").exists());
}

#[test]
fn multi_link_edits_never_replace_either_name() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    let left = ws.0.join("left");
    let right = ws.0.join("right");
    fs::write(&left, "before").unwrap();
    fs::hard_link(&left, &right).unwrap();
    write(&mut turn, &ws.0, "left", "middle");
    write(&mut turn, &ws.0, "right", "after");
    assert!(turn.files.is_empty());
    ws.save(&mut turn, "source", FIRST);
    assert_blocked(&ws, &turn, &["left".into(), "right".into()]);
    assert_eq!(fs::read(&left).unwrap(), b"after");
    assert_eq!(fs::read(&right).unwrap(), b"after");
    fs::write(&right, "still linked").unwrap();
    assert_eq!(fs::read(&left).unwrap(), b"still linked");
}

#[test]
fn hard_link_during_capture_invalidates_the_before_image_even_if_removed_later() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    let path = ws.0.join("edit");
    let alias = ws.0.join("alias");
    fs::write(&path, "before").unwrap();
    turn.prepare("edit", "edit", tools::Mutation::Write("after"));
    fs::hard_link(&path, &alias).unwrap();
    fs::write(&path, "after").unwrap();
    turn.complete("edit", true);
    fs::remove_file(alias).unwrap();
    assert!(turn.files.is_empty());
    assert!(turn.skipped.contains("edit"));
    assert_eq!(fs::read(path).unwrap(), b"after");
}

#[test]
fn hard_link_added_after_preview_blocks_replacement_and_removal_at_final_check() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    fs::write(ws.0.join("edit"), "before").unwrap();
    for name in ["create", "edit"] {
        write(&mut turn, &ws.0, name, "after");
    }
    ws.save(&mut turn, "source", FIRST);
    let approved = preview_source(&ws, &turn).files;
    assert_eq!(approved, ["create", "edit"]);
    for name in &approved {
        fs::hard_link(ws.0.join(name), ws.0.join(format!("{name}.link"))).unwrap();
    }
    assert_blocked(&ws, &turn, &approved);
    for name in &approved {
        let saved = &turn.files[name];
        assert!(restore_file(&ws.0, name, saved.before.clone(), saved.after.as_ref()).is_err());
        let path = ws.0.join(name);
        let alias = ws.0.join(format!("{name}.link"));
        assert_eq!(fs::read(&path).unwrap(), b"after");
        assert_eq!(fs::read(&alias).unwrap(), b"after");
        fs::write(&alias, "linked").unwrap();
        assert_eq!(fs::read(path).unwrap(), b"linked");
    }
}

#[test]
fn a_replacement_with_the_same_bytes_and_mtime_is_not_the_recorded_file() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    write(&mut turn, &ws.0, "created", "after");
    ws.save(&mut turn, "source", FIRST);
    let approved = preview_source(&ws, &turn).files;
    let path = ws.0.join("created");
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    fs::rename(&path, ws.0.join("original")).unwrap();
    fs::write(&path, "after").unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_blocked(&ws, &turn, &approved);
    assert_eq!(fs::read(path).unwrap(), b"after");
}

#[cfg(windows)]
#[test]
fn restoring_a_read_only_delete_leaves_only_one_link() {
    let ws = Workspace::new();
    restore_file(&ws.0, "readonly", Some((b"before".to_vec(), 1)), None).unwrap();
    let path = ws.0.join("readonly");
    assert!(fs::metadata(&path).unwrap().permissions().readonly());
    assert_eq!(
        read_file(&ws.0, "readonly").unwrap().unwrap().bytes,
        b"before"
    );
}

#[test]
fn contradictory_tool_receipts_never_own_a_matching_file() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    for (path, result) in [
        ("cancelled", json!({"status":"canceled"})),
        (
            "failure",
            json!({"status":"completed", "failure":"not written"}),
        ),
        ("exit", json!({"exit_code":1})),
    ] {
        let args = json!({"file_path": path, "content": "same"});
        tools::observe(
            &mut turn,
            &crate::engine::tool_call_message_with_id("Write", Some(&args), Some(path)),
        );
        fs::write(ws.0.join(path), "same").unwrap();
        tools::observe(
            &mut turn,
            &crate::engine::tool_result_patch_with_id("Write", Some(&result), Some(path)),
        );
    }
    ws.save(&mut turn, "source", FIRST);
    assert_blocked(
        &ws,
        &turn,
        &["cancelled".into(), "exit".into(), "failure".into()],
    );
}

#[test]
fn unfinished_change_in_completed_batch_cannot_authorize_deletion() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    turn.engine = "codex".into();
    turn.codex_turn_id = Some("batch".into());
    let mut item = json!({"id":"changes", "changes":[{"path":"file","kind":"add","diff":"same"}]});
    tools::codex_changes(&mut turn, &item, false);
    fs::write(ws.0.join("file"), "same").unwrap();
    item["status"] = json!("completed");
    item["changes"][0]["status"] = json!("inProgress");
    tools::codex_changes(&mut turn, &item, true);
    ws.save(&mut turn, "source", FIRST);
    assert_blocked(&ws, &turn, &["file".into()]);
}

#[test]
fn pruning_an_overlapping_delete_does_not_authorize_the_older_contents() {
    let ws = Workspace::new();
    let mut selected = ws.turn();
    let mut sibling = ws.turn();
    codex_delete(&mut selected, "list.txt", "v1");
    codex_delete(&mut sibling, "list.txt", "v2");
    ws.save(&mut sibling, "sibling", FIRST);
    ws.save(&mut selected, "source", FIRST);
    let paths = ["list.txt".to_string()];
    assert_blocked(&ws, &selected, &paths);
    selected
        .db
        .0
        .lock()
        .execute(
            "UPDATE turn_snapshots SET created_at=0 WHERE session_id LIKE '%:sibling'",
            [],
        )
        .unwrap();
    persistence::prune(&selected.db, &ws.0).unwrap();
    assert_blocked(&ws, &selected, &paths);
    assert!(!ws.0.join("list.txt").exists());
}

#[cfg(windows)]
#[test]
fn failed_read_only_restore_does_not_leave_a_staging_file() {
    let ws = Workspace::new();
    let path = ws.0.join("existing");
    fs::write(&path, "other").unwrap();
    assert!(restore_file(&ws.0, "existing", Some((b"original".to_vec(), 1)), None).is_err());
    assert_eq!(fs::read(path).unwrap(), b"other");
    assert!(!fs::read_dir(&ws.0).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".ccgui-undo-")
    }));
}

#[cfg(windows)]
#[test]
fn read_only_targets_are_conflicts_at_preview_and_restore() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    let path = ws.0.join("created");
    let args = json!({"file_path": "created", "content": "after"});
    tools::observe(
        &mut turn,
        &crate::engine::tool_call_message_with_id("Write", Some(&args), Some("call")),
    );
    fs::write(&path, "after").unwrap();
    let mut permissions = fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions).unwrap();
    tools::observe(
        &mut turn,
        &crate::engine::tool_result_patch_with_id(
            "Write",
            Some(&json!({"status":"completed"})),
            Some("call"),
        ),
    );
    ws.save(&mut turn, "source", FIRST);
    assert_blocked(&ws, &turn, &["created".into()]);
    assert_eq!(fs::read(path).unwrap(), b"after");
}

#[test]
fn single_link_edit_remains_reversible() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    let path = ws.0.join("single");
    fs::write(&path, "before").unwrap();
    write(&mut turn, &ws.0, "single", "after");
    ws.save(&mut turn, "source", FIRST);
    let plan = preview_source(&ws, &turn);
    assert_eq!(plan.files, ["single"]);
    let report = restore(
        &turn.db,
        &ws.0,
        "claude",
        "source",
        &ws.0,
        &anchor(FIRST),
        &plan.files,
    )
    .unwrap();
    assert_eq!(report.reverted, plan.files);
    assert!(report.conflicts.is_empty());
    assert_eq!(fs::read(path).unwrap(), b"before");
}

fn observed_delete(turn: &mut Turn, path: &str, contents: &str) {
    turn.engine = "codex".into();
    turn.codex_turn_id
        .get_or_insert_with(|| turn.live_turn_id.clone());
    let mut item = json!({
        "id":uuid::Uuid::new_v4().to_string(), "status":"inProgress",
        "changes":[{"path":path,"kind":"delete","diff":contents}]
    });
    tools::codex_changes(turn, &item, false);
    fs::remove_file(turn.workspace.join(path)).unwrap();
    item["status"] = json!("completed");
    tools::codex_changes(turn, &item, true);
}

fn save_deletion(ws: &Workspace, root: &Path, path: &str) -> Turn {
    let mut turn = ws.turn();
    turn.workspace = root.into();
    fs::write(root.join(path), "v1").unwrap();
    observed_delete(&mut turn, path, "v1");
    ws.save(&mut turn, "source", FIRST);
    turn
}

fn replay_deletion(ws: &Workspace, a: &Path, first: &str, b: &Path, second: &str) {
    let mut source = save_deletion(ws, a, first);
    let approved = preview(&source.db, &ws.0, "codex", "source", a, &anchor(FIRST))
        .unwrap()
        .files;
    assert_eq!(approved, [first]);
    let check = |db: &Db| {
        let plan = preview(db, &ws.0, "codex", "source", a, &anchor(FIRST)).unwrap();
        assert!(plan.files.is_empty());
        assert_eq!(plan.conflicts, approved);
        assert!(!a.join(first).exists());
        let result = restore(db, &ws.0, "codex", "source", a, &anchor(FIRST), &approved).unwrap();
        assert!(result.reverted.is_empty());
        assert_eq!(result.conflicts, approved);
        assert!(!a.join(first).exists());
    };
    let run = uuid::Uuid::new_v4().to_string();
    start(&source.db, &run, "codex", b, None, PROMPT, &run);
    let active = active_turn(&run).unwrap();
    fs::write(b.join(second), "v2").unwrap();
    observed_delete(&mut active.lock(), second, "v2");
    check(&source.db);
    ws.save(&mut active.lock(), "second", SECOND);
    discard(&run);
    drop(active);
    check(&source.db);
    drop(source.db);
    source.db = Arc::new(Db::open_at(&ws.0.join("undo.db")).unwrap());
    check(&source.db);
}

#[test]
fn later_delete_across_nested_roots_in_both_directions_survives_reopen() {
    for reverse in [false, true] {
        let ws = Workspace::new();
        let child = ws.0.join("child");
        fs::create_dir(&child).unwrap();
        if reverse {
            replay_deletion(&ws, &child, "note", &ws.0, "child/note");
        } else {
            replay_deletion(&ws, &ws.0, "child/note", &child, "note");
        }
    }
}

#[test]
fn unknown_bash_deletion_blocks_old_confirmation_even_after_reopen() {
    let ws = Workspace::new();
    let source = save_deletion(&ws, &ws.0, "note");
    let approved = preview_source(&ws, &source).files;
    assert_eq!(approved, ["note"]);
    let id = uuid::Uuid::new_v4().to_string();
    start(&source.db, &id, "claude", &ws.0, None, PROMPT, &id);
    fs::write(ws.0.join("note"), "v2").unwrap();
    observe(
        &id,
        &crate::engine::tool_call_message("Bash", Some(&json!({"command":"test-placeholder"}))),
    );
    fs::remove_file(ws.0.join("note")).unwrap();
    assert_blocked(&ws, &source, &approved);
    persistence::save(&active_turn(&id).unwrap().lock(), "", &ws.0).unwrap();
    discard(&id);
    drop(source);
    let mut reopened = ws.turn();
    reopened.engine = "codex".into();
    assert_blocked(&ws, &reopened, &approved);
    assert!(!ws.0.join("note").exists());
}

#[test]
fn failed_blob_storage_does_not_erase_a_later_deletion() {
    let ws = Workspace::new();
    let source = save_deletion(&ws, &ws.0, "note");
    let approved = preview_source(&ws, &source).files;
    assert_eq!(approved, ["note"]);
    let mut later = ws.turn();
    fs::write(ws.0.join("note"), "v2").unwrap();
    observed_delete(&mut later, "note", "v2");
    let blobs = ws.0.join("turn-snapshot-blobs");
    let held = ws.0.join("held");
    fs::rename(&blobs, &held).unwrap();
    fs::write(&blobs, "unavailable").unwrap();
    later.started_at_ms = history::parse_ts_ms_str(SECOND).unwrap();
    ws.append_transcript(&later.db, "codex", "later", &[
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":later.codex_turn_id}}),
        json!({"type":"response_item","timestamp":SECOND,"payload":{
            "type":"message","role":"user","content":[{"type":"input_text","text":PROMPT}]
        }}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":later.codex_turn_id}}),
    ]);
    assert!(persistence::save(&later, "later", &ws.0).is_err());
    fs::remove_file(&blobs).unwrap();
    fs::rename(&held, &blobs).unwrap();
    drop(later);
    drop(source);
    let mut reopened = ws.turn();
    reopened.engine = "codex".into();
    assert_blocked(&ws, &reopened, &approved);
    assert!(!ws.0.join("note").exists());
}

#[test]
fn failed_clock_or_manifest_write_leaves_a_gap_after_reopen() {
    for failure in ["UPDATE ON turn_snapshot_clock", "INSERT ON turn_snapshots"] {
        let ws = Workspace::new();
        let source = save_deletion(&ws, &ws.0, "note");
        let approved = preview_source(&ws, &source).files;
        assert_eq!(approved, ["note"]);
        let mut later = ws.turn();
        codex_delete(&mut later, "note", "v2");
        later
            .db
            .0
            .lock()
            .execute_batch(&format!(
                "CREATE TRIGGER fail_save BEFORE {failure}
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;"
            ))
            .unwrap();
        assert!(persistence::save(&later, "", &ws.0).is_err());
        later
            .db
            .0
            .lock()
            .execute_batch("DROP TRIGGER fail_save")
            .unwrap();
        drop(later);
        drop(source);
        let mut reopened = ws.turn();
        reopened.engine = "codex".into();
        assert_blocked(&ws, &reopened, &approved);
        assert!(preview_source(&ws, &reopened).incomplete);
        assert!(!ws.0.join("note").exists());
        // A newly started turn can use the recovered revision as its boundary.
        let mut next = ws.turn();
        write(&mut next, &ws.0, "fresh", "ok");
        ws.save(&mut next, "next", SECOND);
        assert_eq!(
            preview(&next.db, &ws.0, "claude", "next", &ws.0, &anchor(SECOND))
                .unwrap()
                .files,
            ["fresh"]
        );
    }
}

#[test]
fn abandoned_mutation_is_a_gap_but_an_active_unrelated_write_is_not() {
    let ws = Workspace::new();
    let source = save_deletion(&ws, &ws.0, "note");
    let approved = preview_source(&ws, &source).files;
    assert_eq!(approved, ["note"]);
    let run = uuid::Uuid::new_v4().to_string();
    start(&source.db, &run, "claude", &ws.0, None, PROMPT, &run);
    observe(
        &run,
        &crate::engine::tool_call_message(
            "Write",
            Some(&json!({"path":"different","content":"ok"})),
        ),
    );
    assert_eq!(preview_source(&ws, &source).files, approved);
    // Simulate losing the in-memory scope before finish can persist it.
    discard(&run);
    drop(source);
    let mut reopened = ws.turn();
    reopened.engine = "codex".into();
    assert_blocked(&ws, &reopened, &approved);
    assert!(!ws.0.join("note").exists());
}

#[test]
fn parallel_confirmation_is_single_use_per_path_even_after_manual_delete() {
    let ws = Workspace::new();
    let mut source = ws.turn();
    for path in ["a", "b"] {
        fs::write(ws.0.join(path), "v1").unwrap();
        observed_delete(&mut source, path, "v1");
    }
    ws.save(&mut source, "source", FIRST);
    let plan = preview_source(&ws, &source);
    assert_eq!(plan.files, ["a", "b"]);
    let approve = |db: &Db, paths: &[String]| {
        restore(db, &ws.0, "codex", "source", &ws.0, &anchor(FIRST), paths).unwrap()
    };
    let results = std::thread::scope(|scope| {
        let worker = scope.spawn(|| approve(&source.db, &plan.files[..1]));
        [
            approve(&source.db, &plan.files[..1]),
            worker.join().unwrap(),
        ]
    });
    assert_eq!(results.iter().filter(|r| r.reverted == ["a"]).count(), 1);
    assert_eq!(results.iter().filter(|r| r.conflicts == ["a"]).count(), 1);
    assert_eq!(fs::read(ws.0.join("a")).unwrap(), b"v1");
    fs::remove_file(ws.0.join("a")).unwrap();
    drop(source);
    let mut reopened = ws.turn();
    reopened.engine = "codex".into();
    let fresh = preview_source(&ws, &reopened);
    assert_eq!(fresh.conflicts, ["a"]);
    assert_eq!(fresh.files, ["b"]);
    let result = approve(&reopened.db, &plan.files);
    assert_eq!(result.conflicts, ["a"]);
    assert_eq!(result.reverted, ["b"]);
    assert!(!ws.0.join("a").exists());
    assert_eq!(fs::read(ws.0.join("b")).unwrap(), b"v1");
}

#[test]
fn unsupported_owner_evidence_and_a_changed_target_leave_current_contents_intact() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    for path in ["ownership", "policy", "changed"] {
        fs::write(ws.0.join(path), "old").unwrap();
        write(&mut turn, &ws.0, path, "new");
    }
    turn.files
        .get_mut("ownership")
        .unwrap()
        .before_security
        .as_mut()
        .unwrap()
        .owner = "unknown".into();
    turn.files
        .get_mut("policy")
        .unwrap()
        .before_security
        .as_mut()
        .unwrap()
        .policy = "unsupported".into();
    ws.save(&mut turn, "source", FIRST);
    let plan = preview_source(&ws, &turn);
    assert_eq!(plan.files, ["changed"]);
    assert_eq!(plan.conflicts, ["ownership", "policy"]);
    fs::write(ws.0.join("changed"), "manual").unwrap();
    let mode = permission_mode(&fs::metadata(ws.0.join("ownership")).unwrap());
    assert_blocked(
        &ws,
        &turn,
        &["changed".into(), "ownership".into(), "policy".into()],
    );
    assert_eq!(fs::read(ws.0.join("policy")).unwrap(), b"new");
    assert_eq!(fs::read(ws.0.join("ownership")).unwrap(), b"new");
    assert_eq!(
        permission_mode(&fs::metadata(ws.0.join("ownership")).unwrap()),
        mode
    );
    assert_eq!(fs::read(ws.0.join("changed")).unwrap(), b"manual");
}

#[test]
fn directory_case_alias_conflicts_while_active_after_finish_and_after_reopen() {
    let ws = Workspace::new();
    let real = ws.0.join("workspace");
    fs::create_dir(&real).unwrap();
    if !ws.0.join("WORKSPACE").is_dir() {
        eprintln!("unsupported volume test: case-insensitive directory aliases");
        return;
    }
    replay_deletion(&ws, &real, "note", &ws.0, "WORKSPACE/note");
}

#[test]
fn directory_alias_blocks_restore_but_never_authorizes_a_symlink_write() {
    let ws = Workspace::new();
    let real = ws.0.join("real");
    fs::create_dir(&real).unwrap();
    let alias = ws.0.join("alias");
    #[cfg(windows)]
    let result = std::os::windows::fs::symlink_dir(&real, &alias);
    #[cfg(unix)]
    let result = std::os::unix::fs::symlink(&real, &alias);
    if let Err(error) = result {
        #[cfg(windows)]
        if error.raw_os_error() == Some(1314) {
            eprintln!("unsupported volume test: directory symlink privilege unavailable");
            return;
        }
        panic!("creating test directory alias: {error}");
    }
    replay_deletion(&ws, &real, "note", &ws.0, "alias/note");
    assert!(restore_file(&ws.0, "alias/note", Some((b"old".to_vec(), 0)), None).is_err());
    assert!(!real.join("note").exists());
}

#[test]
fn greek_final_sigma_deletions_respect_observed_case_sensitivity() {
    let ws = Workspace::new();
    let one = "κόσμος.txt";
    let two = "ΚΌΣΜΟΣ.txt";
    fs::write(ws.0.join(one), "probe").unwrap();
    // Some insensitive filesystems use a narrower Unicode table. A
    // negative lookup for the uppercase spelling alone cannot prove that
    // the directory is sensitive.
    let insensitive = ws.0.join("κόσμος.TXT").exists();
    fs::remove_file(ws.0.join(one)).unwrap();
    if insensitive {
        replay_deletion(&ws, &ws.0, one, &ws.0, two);
        eprintln!("unsupported volume test: distinct case-sensitive Greek entries");
    } else {
        eprintln!("unsupported volume test: insensitive Greek volume");
        let source = save_deletion(&ws, &ws.0, one);
        let mut b = ws.turn();
        codex_delete(&mut b, two, "v2");
        ws.save(&mut b, "second", SECOND);
        let plan = preview_source(&ws, &source);
        assert_eq!(plan.files, [one]);
        let report = restore(
            &source.db,
            &ws.0,
            "codex",
            "source",
            &ws.0,
            &anchor(FIRST),
            &plan.files,
        )
        .unwrap();
        assert_eq!(report.reverted, [one]);
        assert_eq!(fs::read(ws.0.join(one)).unwrap(), b"v1");
        assert!(!ws.0.join(two).exists());
    }
}

#[derive(Default)]
struct ReplaySink;
impl crate::event_sink::Emit for ReplaySink {
    fn emit_json(&self, _: &str, _: &str) {}
}

#[test]
fn settlement_must_match_both_operation_and_call_id() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    let args = json!({"path":"file","content":"updated"});
    tools::observe(
        &mut turn,
        &crate::engine::tool_call_message_with_id("write", Some(&args), Some("call")),
    );
    fs::write(ws.0.join("file"), "updated").unwrap();
    for (op, id) in [("read", "call"), ("write", "other")] {
        tools::observe(&mut turn, &crate::engine::tool_settled(op, Some(id)));
        assert_eq!(turn.pending.len(), 1);
    }
    tools::observe(
        &mut turn,
        &crate::engine::tool_settled("write", Some("call")),
    );
    assert!(turn.pending.is_empty() && turn.files.is_empty());
    assert!(turn.skipped.contains("file"));
}

#[tokio::test]
async fn pi_raw_names_and_reverse_receipts_capture_only_confirmed_writes() {
    use crate::engine::{
        pi_family,
        reader::{TurnCore, TurnState},
        Engine,
    };
    for adapter in [pi_family::pi(), pi_family::omp()] {
        let ws = Workspace::new();
        let turn = ws.turn();
        let id = turn.live_turn_id.clone();
        start(&turn.db, &id, adapter.id(), &ws.0, None, PROMPT, &id);
        let core = TurnCore {
            sink: crate::event_sink::EventSink::new(Arc::new(ReplaySink)),
            registry: Arc::default(),
            engine_id: adapter.id().into(),
            run_id: id.clone(),
            db: None,
            followup: None,
        };
        pi_family::SNAPSHOT_RUN
            .scope(id.clone(), async {
                let mut state = TurnState::new(None);
                let mut dispatch = |frame: serde_json::Value| {
                    let mut events = vec![];
                    adapter.parse_line(&frame.to_string(), &mut events);
                    assert_eq!(events.len(), 1);
                    core.dispatch_event(&mut state, events.pop().unwrap());
                };
                for (call, name, intent) in [
                    ("one", "write", None),
                    ("two", "write", Some("Update summary")),
                    ("failed", "write", Some("write")),
                    ("unrelated", "read", Some("write")),
                ] {
                    dispatch(
                        json!({"type":"tool_execution_start","toolName":name,"intent":intent,
                    "toolCallId":call,"args":{"path":call,"content":"next"}}),
                    );
                    fs::write(ws.0.join(call), "next").unwrap();
                }
                let active = active_turn(&id).unwrap();
                assert_eq!(active.lock().pending.len(), 3);
                dispatch(json!({"type":"tool_execution_end","toolName":"read",
                "toolCallId":"one","result":{"status":"completed"}}));
                assert_eq!(active.lock().pending.len(), 3);
                dispatch(json!({"type":"tool_execution_end","toolName":"write",
                "toolCallId":"other","result":{"status":"completed"}}));
                assert_eq!(active.lock().pending.len(), 3);
                for (call, name) in [
                    ("unrelated", "read"),
                    ("failed", "write"),
                    ("two", "write"),
                    ("one", "write"),
                ] {
                    dispatch(
                        json!({"type":"tool_execution_end","toolName":name,"toolCallId":call,
                    "isError":call=="failed","result":{"status":"completed"}}),
                    );
                }
                let turn = active.lock();
                assert!(turn.pending.is_empty());
                assert_eq!(
                    turn.files.keys().map(String::as_str).collect::<Vec<_>>(),
                    ["one", "two"]
                );
                assert_eq!(turn.skipped, HashSet::from(["failed".to_owned()]));
                assert!(turn.incomplete && turn.path_evidence_complete);
                assert!(!turn.touched_paths.contains("unrelated"));
            })
            .await;
        discard(&id);
    }
}

#[tokio::test]
async fn simulated_claude_followup_keeps_both_file_receipts_in_one_snapshot() {
    use crate::engine::{
        reader::{TurnCore, TurnState},
        registry::FollowupPrefs,
    };
    let ws = Workspace::new();
    let turn = ws.turn();
    let run = turn.live_turn_id.clone();
    let core = TurnCore {
        sink: crate::event_sink::EventSink::new(Arc::new(ReplaySink)),
        registry: Arc::default(),
        engine_id: "claude".into(),
        run_id: run.clone(),
        db: None,
        followup: Some(FollowupPrefs {
            workspace: ws.0.clone(),
            bin: "test-placeholder".into(),
            signature: None,
            provider_id: None,
        }),
    };
    start(
        &turn.db,
        &run,
        "claude",
        &ws.0,
        Some("source"),
        PROMPT,
        &run,
    );
    active_turn(&run).unwrap().lock().started_at_ms = history::parse_ts_ms_str(FIRST).unwrap();
    ws.append_transcript(
        &turn.db,
        "claude",
        "source",
        &[
            claude_prompt(FIRST),
            json!({"type":"assistant","message":{"role":"assistant","content":[
                {"type":"tool_use","name":"Write","id":"a","input":{}},
                {"type":"tool_use","name":"Write","id":"b","input":{}}
            ]}}),
        ],
    );
    let mut state = TurnState::new(Some("source".into()));
    let done = || EngineEvent::Done {
        session_id: None,
        usage: None,
    };
    for (name, pending) in [("a", 1), ("b", 0)] {
        core.dispatch_event(&mut state, EngineEvent::BackgroundTasks { pending });
        core.dispatch_event(
            &mut state,
            crate::engine::tool_call_message_with_id(
                "Write",
                Some(&json!({"path":name, "content":"new"})),
                Some(name),
            ),
        );
        fs::write(ws.0.join(name), "new").unwrap();
        core.dispatch_event(
            &mut state,
            crate::engine::tool_result_patch_with_id(
                "Write",
                Some(&json!({"status":"completed"})),
                Some(name),
            ),
        );
        core.dispatch_event(&mut state, done());
        assert_eq!(active_turn(&run).is_some(), pending != 0);
    }
    core.dispatch_event(&mut state, done());
    drop(state);
    let plan = preview_source(&ws, &turn);
    assert_eq!(plan.files, ["a", "b"]);
    assert!(plan.conflicts.is_empty());
    let report = restore(
        &turn.db,
        &ws.0,
        "claude",
        "source",
        &ws.0,
        &anchor(FIRST),
        &plan.files,
    )
    .unwrap();
    assert_eq!(report.reverted, ["a", "b"]);
    assert!(!ws.0.join("a").exists() && !ws.0.join("b").exists());
}

#[test]
fn single_use_reservation_survives_a_crash_before_publication() {
    let ws = Workspace::new();
    let source = save_deletion(&ws, &ws.0, "note");
    let plan = preview_source(&ws, &source);
    assert_eq!(plan.files, ["note"]);
    let saved = persistence::load(&source.db, &ws.0, &ws.0, "codex", "source", &anchor(FIRST))
        .unwrap()
        .unwrap();
    persistence::reserve(&source.db, &saved, "note").unwrap();
    drop(source);
    let mut reopened = ws.turn();
    reopened.engine = "codex".into();
    assert_blocked(&ws, &reopened, &plan.files);
    assert!(!ws.0.join("note").exists());
}

#[test]
fn unrelated_nested_deletion_does_not_consume_an_approved_path() {
    let ws = Workspace::new();
    let child = ws.0.join("child");
    fs::create_dir(&child).unwrap();
    let source = save_deletion(&ws, &ws.0, "child/a");
    let mut other = ws.turn();
    other.workspace = child;
    codex_delete(&mut other, "b", "v2");
    ws.save(&mut other, "other", SECOND);
    let plan = preview_source(&ws, &source);
    assert_eq!(plan.files, ["child/a"]);
    let report = restore(
        &source.db,
        &ws.0,
        "codex",
        "source",
        &ws.0,
        &anchor(FIRST),
        &plan.files,
    )
    .unwrap();
    assert_eq!(report.reverted, ["child/a"]);
    assert_eq!(fs::read(ws.0.join("child/a")).unwrap(), b"v1");
    assert!(!ws.0.join("child/b").exists());
}
