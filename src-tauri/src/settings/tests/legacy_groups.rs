use super::super::legacy_groups::import_legacy_groups_from;
use super::{insert_workspace, Scratch, Value};

fn group_of(db: &crate::db::Db, id: &str) -> Option<String> {
    let conn = db.0.lock();
    conn.query_row(
        "SELECT group_id FROM workspaces WHERE id=?1",
        rusqlite::params![id],
        |r| r.get(0),
    )
    .unwrap()
}

/// Mirrors the real upgrade: the new app already has one user-made group
/// with a stale settings-map assignment, the legacy app has three groups
/// and per-workspace `settings.groupId` rows.
#[test]
fn legacy_group_import_merges_and_assigns() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    insert_workspace(&db, "ws-new", "/repos/desktop-cc-gui");
    insert_workspace(&db, "ws-jb", "/repos/jetbrains-cc-gui");
    insert_workspace(&db, "ws-free", "/repos/sub2api");

    std::fs::write(
        scratch.path("settings.json"),
        r#"{
            "theme": "system",
            "workspaceGroups": [{"id": "g-new", "name": "测试", "sortOrder": 0}],
            "workspaceGroupAssignments": {"ws-new": "g-new"},
            "claudeBin": null
        }"#,
    )
    .unwrap();
    std::fs::write(
        scratch.path("legacy-settings.json"),
        r#"{
            "workspaceGroups": [
                {"id": "g-oss", "name": "开源项目", "sortOrder": 0, "copiesFolder": null},
                {"id": "g-relay", "name": "中转站项目", "sortOrder": 1, "copiesFolder": "/copies"},
                {"id": "g-knowledge", "name": "知识项目", "sortOrder": 2, "copiesFolder": null}
            ]
        }"#,
    )
    .unwrap();
    std::fs::write(
        scratch.path("legacy-workspaces.json"),
        r#"[
            {"path": "/repos/desktop-cc-gui", "settings": {"groupId": "g-oss"}},
            {"path": "/repos/jetbrains-cc-gui", "settings": {"groupId": "g-oss"}},
            {"path": "/repos/sub2api", "settings": {"groupId": "g-relay"}},
            {"path": "/repos/unknown", "settings": {"groupId": "g-dangling"}}
        ]"#,
    )
    .unwrap();

    import_legacy_groups_from(
        &db,
        &scratch.path("settings.json"),
        &scratch.path("legacy-settings.json"),
        &scratch.path("legacy-workspaces.json"),
    )
    .unwrap();

    let merged: Value =
        serde_json::from_str(&std::fs::read_to_string(scratch.path("settings.json")).unwrap())
            .unwrap();
    // Obsolete key stripped, unrelated keys preserved.
    assert!(merged.get("workspaceGroupAssignments").is_none());
    assert_eq!(merged.get("theme").and_then(Value::as_str), Some("system"));
    assert!(merged.get("claudeBin").is_some());
    let groups = merged
        .get("workspaceGroups")
        .and_then(Value::as_array)
        .unwrap();
    // Existing group untouched; legacy groups appended in legacy order,
    // keeping their ids and copiesFolder.
    assert_eq!(groups.len(), 4);
    assert_eq!(groups[0]["id"], "g-new");
    assert_eq!(groups[0]["sortOrder"], 0);
    assert_eq!(groups[1]["id"], "g-oss");
    assert_eq!(groups[1]["sortOrder"], 1);
    assert_eq!(groups[2]["id"], "g-relay");
    assert_eq!(groups[2]["copiesFolder"], "/copies");
    assert_eq!(groups[3]["id"], "g-knowledge");

    // The explicit new-app assignment wins over the legacy one; legacy
    // fills the rest; dangling group ids are skipped.
    assert_eq!(group_of(&db, "ws-new").as_deref(), Some("g-new"));
    assert_eq!(group_of(&db, "ws-jb").as_deref(), Some("g-oss"));
    assert_eq!(group_of(&db, "ws-free").as_deref(), Some("g-relay"));
}

/// A name collision adopts the existing group, and legacy assignments to
/// it still resolve.
#[test]
fn legacy_group_import_dedupes_by_name() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    insert_workspace(&db, "ws-1", "/repos/a");
    std::fs::write(
        scratch.path("settings.json"),
        r#"{"workspaceGroups": [{"id": "g-existing", "name": "开源项目", "sortOrder": 0}]}"#,
    )
    .unwrap();
    std::fs::write(
        scratch.path("legacy-settings.json"),
        r#"{"workspaceGroups": [{"id": "g-legacy", "name": "开源项目", "sortOrder": 0}]}"#,
    )
    .unwrap();
    std::fs::write(
        scratch.path("legacy-workspaces.json"),
        r#"[{"path": "/repos/a", "settings": {"groupId": "g-legacy"}}]"#,
    )
    .unwrap();

    import_legacy_groups_from(
        &db,
        &scratch.path("settings.json"),
        &scratch.path("legacy-settings.json"),
        &scratch.path("legacy-workspaces.json"),
    )
    .unwrap();

    let merged: Value =
        serde_json::from_str(&std::fs::read_to_string(scratch.path("settings.json")).unwrap())
            .unwrap();
    assert_eq!(
        merged
            .get("workspaceGroups")
            .and_then(Value::as_array)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(group_of(&db, "ws-1").as_deref(), Some("g-existing"));
}

/// Fresh machine: no legacy files, no settings file — nothing is created.
#[test]
fn legacy_group_import_noop_without_legacy() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    import_legacy_groups_from(
        &db,
        &scratch.path("settings.json"),
        &scratch.path("missing-settings.json"),
        &scratch.path("missing-workspaces.json"),
    )
    .unwrap();
    assert!(!scratch.path("settings.json").exists());
}

#[test]
fn failed_group_transaction_preserves_assignments_for_retry() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    insert_workspace(&db, "assigned", "/assigned");
    insert_workspace(&db, "legacy", "/legacy");
    let path = scratch.path("settings.json");
    let old = scratch.path("legacy-settings.json");
    let workspaces = scratch.path("legacy-workspaces.json");
    std::fs::write(
        &path,
        r#"{"theme":"light", "workspaceGroups":[{"id":"mine","name":"Mine"}],
            "workspaceGroupAssignments":{"assigned":"mine"}}"#,
    )
    .unwrap();
    std::fs::write(&old, r#"{"workspaceGroups":[{"id":"old","name":"Old"}]}"#).unwrap();
    std::fs::write(
        &workspaces,
        r#"[{"path":"/legacy","settings":{"groupId":"old"}},
            {"path":"/assigned","settings":{"groupId":"old"}}]"#,
    )
    .unwrap();
    let import = || import_legacy_groups_from(&db, &path, &old, &workspaces);
    let read = || serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap();

    // Fail after the first assignment, so the whole transaction has to roll back.
    db.0.lock()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_group BEFORE UPDATE OF group_id ON workspaces
         WHEN NEW.id='legacy' BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )
        .unwrap();
    assert!(import().unwrap_err().contains("injected failure"));
    assert_eq!(group_of(&db, "assigned"), None);
    assert_eq!(group_of(&db, "legacy"), None);
    let pending = read();
    assert_eq!(pending["workspaceGroups"][1]["id"], "old");
    assert_eq!(pending["workspaceGroupAssignments"]["assigned"], "mine");

    db.0.lock()
        .execute_batch("DROP TRIGGER fail_group")
        .unwrap();
    import().unwrap();
    import().unwrap();
    let saved = read();
    assert!(saved.get("workspaceGroupAssignments").is_none());
    assert_eq!(saved["theme"], "light");
    assert_eq!(saved["workspaceGroups"].as_array().unwrap().len(), 2);
    assert_eq!(group_of(&db, "assigned").as_deref(), Some("mine"));
    assert_eq!(group_of(&db, "legacy").as_deref(), Some("old"));
}

#[test]
fn unreadable_current_settings_are_not_replaced_by_legacy_groups() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    let path = scratch.path("settings.json");
    let old = scratch.path("legacy-settings.json");
    let bytes = b"{\"language\":\"zh\"}\xff";
    std::fs::write(&path, bytes).unwrap();
    std::fs::write(&old, r#"{"workspaceGroups":[{"id":"old","name":"Old"}]}"#).unwrap();
    let result = import_legacy_groups_from(&db, &path, &old, &scratch.path("missing.json"));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(result.unwrap_err().contains("settings.json"));
}

#[test]
fn malformed_legacy_sources_leave_the_import_retryable() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    insert_workspace(&db, "w", "/repo");
    let path = scratch.path("settings.json");
    let old = scratch.path("legacy-settings.json");
    let workspaces = scratch.path("legacy-workspaces.json");
    let import = || import_legacy_groups_from(&db, &path, &old, &workspaces);
    std::fs::write(&old, "{").unwrap();
    assert!(import().unwrap_err().contains("legacy-settings.json"));
    std::fs::write(&old, r#"{"workspaceGroups":[{"id":"old","name":"Old"}]}"#).unwrap();
    for bad in ["[", "{}"] {
        std::fs::write(&workspaces, bad).unwrap();
        assert!(import().unwrap_err().contains("legacy-workspaces.json"));
        assert!(!path.exists());
        assert_eq!(group_of(&db, "w"), None);
    }
    std::fs::write(
        &workspaces,
        r#"[{"path":"/repo","settings":{"groupId":"old"}}]"#,
    )
    .unwrap();
    import().unwrap();
    assert_eq!(group_of(&db, "w").as_deref(), Some("old"));
}

#[test]
fn imported_group_aliases_are_remapped_without_changing_valid_assignments() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    // db::legacy imports workspace parents before settings and carries their
    // original settings.groupId into SQLite. A path conflict keeps a local id.
    for (id, group) in [("legacy", "old"), ("mine", "chosen")] {
        insert_workspace(&db, id, &format!("/{id}"));
        db.0.lock()
            .execute(
                "UPDATE workspaces SET group_id=?2 WHERE id=?1",
                rusqlite::params![id, group],
            )
            .unwrap();
    }
    let path = scratch.path("settings.json");
    let old = scratch.path("legacy-settings.json");
    let workspaces = scratch.path("legacy-workspaces.json");
    std::fs::write(
        &path,
        r#"{"workspaceGroups":[{"id":"local","name":"Shared"},{"id":"chosen","name":"Chosen"}]}"#,
    )
    .unwrap();
    std::fs::write(
        &old,
        r#"{"workspaceGroups":[{"id":"old","name":"Shared"}]}"#,
    )
    .unwrap();
    std::fs::write(
        &workspaces,
        r#"[{"path":"/legacy","settings":{"groupId":"old"}},
            {"path":"/mine","settings":{"groupId":"old"}}]"#,
    )
    .unwrap();
    for _ in 0..2 {
        import_legacy_groups_from(&db, &path, &old, &workspaces).unwrap();
        assert_eq!(group_of(&db, "legacy").as_deref(), Some("local"));
        assert_eq!(group_of(&db, "mine").as_deref(), Some("chosen"));
    }
}

#[test]
fn workspace_failure_does_not_consume_pending_group_choices_before_retry() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    let path = scratch.path("settings.json");
    let old = scratch.path("legacy-settings.json");
    let workspaces = scratch.path("legacy-workspaces.json");
    let original = r#"{"workspaceGroups":[{"id":"local","name":"Shared"},{"id":"preferred","name":"Preferred"}],"workspaceGroupAssignments":{"w":"preferred"}}"#;
    std::fs::write(&path, original).unwrap();
    std::fs::write(
        &old,
        r#"{"workspaceGroups":[{"id":"old","name":"Shared"}]}"#,
    )
    .unwrap();
    std::fs::write(
        &workspaces,
        r#"[{"id":"w","path":"/w","settings":{"groupId":"old"}}]"#,
    )
    .unwrap();
    let import = |result| {
        crate::import_legacy_sidebar(result, || {
            import_legacy_groups_from(&db, &path, &old, &workspaces)
        })
    };

    import(Err("injected workspace failure".to_string()));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    insert_workspace(&db, "w", "/w");
    db.0.lock()
        .execute("UPDATE workspaces SET group_id='old' WHERE id='w'", [])
        .unwrap();
    import(Ok(()));
    assert_eq!(group_of(&db, "w").as_deref(), Some("preferred"));
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(stored.get("workspaceGroupAssignments").is_none());
}
