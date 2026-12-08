use super::*;
use crate::engine::EngineEvent;
use serde_json::json;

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
        start(&db, &id, "claude", &self.0, None, "undo this");
        Arc::try_unwrap(RUNS.lock().remove(&id).unwrap())
            .ok()
            .unwrap()
            .into_inner()
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn anchor(tail: Option<u32>) -> ForkAnchor {
    ForkAnchor {
        user_text_sha256: text_sha256_hex("undo this"),
        seq_hint: None,
        tail_occurrence: tail,
    }
}

fn write(turn: &mut Turn, root: &Path, path: &str, text: &str) {
    let args = json!({"file_path": path, "content": text});
    let start = crate::engine::tool_call_message_with_id("Write", Some(&args), Some(path));
    tools::observe(turn, &start);
    fs::write(root.join(path), text).unwrap();
    let done = crate::engine::tool_result_patch_with_id(
        "Write",
        Some(&json!({"status":"completed"})),
        Some(path),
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
    fs::write(root.join(".env"), "before").unwrap();
    fs::write(root.join("manual.txt"), "before").unwrap();
    write(&mut turn, root, ".gitignore", "");
    write(&mut turn, root, ".env", "changed");
    write(&mut turn, root, ".github/new.yml", "new");
    fs::write(root.join("manual.txt"), "human change").unwrap();
    fs::write(root.join("sibling.txt"), "new elsewhere").unwrap();
    persistence::save(&turn, "session", root).unwrap();
    let plan = preview(&turn.db, root, "claude", "session", root, &anchor(None)).unwrap();
    assert_eq!(plan.files, [".env", ".github/new.yml", ".gitignore"]);
    assert!(plan.conflicts.is_empty());
    let report = restore(
        &turn.db,
        root,
        "claude",
        "session",
        root,
        &anchor(None),
        &plan.files,
    )
    .unwrap();
    assert_eq!(report.reverted, plan.files);
    assert_eq!(fs::read(root.join(".gitignore")).unwrap(), b"secret.log\n");
    assert_eq!(fs::read(root.join(".env")).unwrap(), b"before");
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
    persistence::save(&first, "session", root).unwrap();
    let mut second = ws.turn();
    write(&mut second, root, "later.txt", "second");
    write(&mut second, root, "unrelated.txt", "second turn");
    persistence::save(&second, "session", root).unwrap();

    let plan = preview(&first.db, root, "claude", "session", root, &anchor(Some(1))).unwrap();
    assert_eq!(plan.files, ["human.txt", "removed.txt"]);
    assert_eq!(plan.conflicts, ["later.txt"]);
    fs::write(root.join("human.txt"), "manual now").unwrap();
    let report = restore(
        &first.db,
        root,
        "claude",
        "session",
        root,
        &anchor(Some(1)),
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
    write(&mut turn, &ws.0, ".env", "first");
    persistence::save(&turn, "source", &ws.0).unwrap();
    let sibling = uuid::Uuid::new_v4().to_string();
    start(
        &turn.db,
        &sibling,
        "omp",
        &ws.0,
        Some("sibling"),
        "different",
    );
    observe(
        &sibling,
        &crate::engine::tool_call_message(
            "Write",
            Some(&json!({"path":".env", "content":"second"})),
        ),
    );
    let plan = preview(&turn.db, &ws.0, "claude", "source", &ws.0, &anchor(None)).unwrap();
    discard(&sibling);
    assert!(plan.other_running);
    assert!(plan.files.is_empty());
    assert_eq!(plan.conflicts, [".env"]);
}

#[test]
fn plain_turn_never_resolves_or_reads_the_workspace_at_launch() {
    let ws = Workspace::new();
    let db = Arc::new(Db::open_at(&ws.0.join("undo.db")).unwrap());
    let id = uuid::Uuid::new_v4().to_string();
    start(&db, &id, "claude", &ws.0, None, "question only");
    observe(
        &id,
        &crate::engine::tool_call_message("Read", Some(&json!({"path":".env"}))),
    );
    observe(&id, &EngineEvent::Delta("answer".into()));
    let turn = Arc::try_unwrap(RUNS.lock().remove(&id).unwrap())
        .ok()
        .unwrap()
        .into_inner();
    assert!(turn.root.get().is_none());
    assert!(turn.files.is_empty() && turn.pending.is_empty());
}

#[test]
fn codex_native_patch_can_supply_before_image_even_after_the_edit() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    turn.engine = "codex".into();
    fs::write(ws.0.join(".env"), "user setting\nnew\n").unwrap();
    let item = json!({
        "id":"patch-1", "status":"completed",
        "changes":[{"path":".env","kind":{"type":"update","movePath":null},"diff":"@@ -2 +2 @@\n-old\n+new\n"}]
    });
    tools::codex_changes(&mut turn, &item, true);
    let state = turn.files.get(".env").unwrap();
    assert_eq!(state.before.as_ref().unwrap().0, b"user setting\nold\n");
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
fn first_turn_and_repeated_prompt_offsets_stay_in_order() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    fs::write(ws.0.join("file"), "seed").unwrap();
    write(&mut turn, &ws.0, "file", "first");
    persistence::save(&turn, "assigned", &ws.0).unwrap();
    let repeated = ws.turn();
    persistence::save(&repeated, "assigned", &ws.0).unwrap();
    assert!(
        preview(&turn.db, &ws.0, "claude", "assigned", &ws.0, &anchor(None))
            .unwrap()
            .files
            .is_empty()
    );
    assert_eq!(
        preview(
            &turn.db,
            &ws.0,
            "claude",
            "assigned",
            &ws.0,
            &anchor(Some(1))
        )
        .unwrap()
        .files,
        ["file"]
    );
}

#[test]
fn expired_rows_and_their_blobs_are_pruned() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    fs::write(ws.0.join("file"), "seed").unwrap();
    write(&mut turn, &ws.0, "file", "modified");
    persistence::save(&turn, "session", &ws.0).unwrap();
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
        !preview(&turn.db, &ws.0, "claude", "session", &ws.0, &anchor(None))
            .unwrap()
            .available
    );
}
