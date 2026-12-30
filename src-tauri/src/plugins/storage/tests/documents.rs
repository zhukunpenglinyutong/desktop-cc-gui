use super::*;

#[test]
fn atomic_write_is_cas_and_keeps_rolling_backup() {
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    let roots = roots(&scratch);

    let WriteResult::Written { version: first } =
        write_text_at(&state_path, &roots, id, "state/doc.json", "one", None).unwrap()
    else {
        panic!("initial write conflicted")
    };
    assert_eq!(
        read_text_at(&state_path, &roots, id, "state/doc.json")
            .unwrap()
            .unwrap()
            .content,
        "one"
    );
    let WriteResult::Written { version: second } = write_text_at(
        &state_path,
        &roots,
        id,
        "state/doc.json",
        "two",
        Some(first.clone()),
    )
    .unwrap() else {
        panic!("fresh write conflicted")
    };
    assert_ne!(first, second);
    let root = roots.data.join("plugin-data").join(id);
    assert_eq!(
        std::fs::read_to_string(root.join("state/doc.json.bak")).unwrap(),
        "one"
    );

    let conflict = write_text_at(
        &state_path,
        &roots,
        id,
        "state/doc.json",
        "stale",
        Some(first),
    )
    .unwrap();
    assert!(
        matches!(conflict, WriteResult::Conflict { current_version: Some(version) } if version == second)
    );
    assert_eq!(
        std::fs::read_to_string(root.join("state/doc.json")).unwrap(),
        "two"
    );
}

#[test]
fn concurrent_writers_have_one_winner_and_one_conflict() {
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    let roots = roots(&scratch);
    let WriteResult::Written { version: initial } =
        write_text_at(&state_path, &roots, id, "doc", "zero", None).unwrap()
    else {
        panic!("initial write conflicted")
    };
    let a_state = state_path.clone();
    let b_state = state_path.clone();
    let a_roots = roots.clone();
    let b_roots = roots.clone();
    let version_a = initial.clone();
    let version_b = initial;
    let a = std::thread::spawn(move || {
        write_text_at(&a_state, &a_roots, id, "doc", "a", Some(version_a))
    });
    let b = std::thread::spawn(move || {
        write_text_at(&b_state, &b_roots, id, "doc", "b", Some(version_b))
    });
    let results = [a.join().unwrap(), b.join().unwrap()];
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Ok(WriteResult::Written { .. })))
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Ok(WriteResult::Conflict { .. })))
            .count(),
        1
    );
}

#[test]
fn custom_location_and_file_listing_are_plugin_isolated() {
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    enabled_state(&state_path, "vendor.one");
    let mut state = crate::plugins::state::read_state(&state_path).unwrap();
    let mut second = crate::plugins::state::PluginRecord::fresh("test", 1);
    second.permissions = vec!["plugin.storage".into()];
    state.plugins.insert("vendor.two".into(), second);
    crate::plugins::state::write_state(&state_path, &state).unwrap();
    let roots = roots(&scratch);
    let custom = scratch.path("custom");
    for id in ["vendor.one", "vendor.two"] {
        select_location_at(
            &state_path,
            &roots,
            id,
            StorageLocationSelection {
                kind: StorageLocationKind::Custom,
                path: Some(custom.to_string_lossy().into()),
            },
        )
        .unwrap();
    }
    write_text_at(
        &state_path,
        &roots,
        "vendor.one",
        "shared/file",
        "one",
        None,
    )
    .unwrap();
    write_text_at(
        &state_path,
        &roots,
        "vendor.two",
        "shared/file",
        "two",
        None,
    )
    .unwrap();
    assert_eq!(
        read_text_at(&state_path, &roots, "vendor.one", "shared/file")
            .unwrap()
            .unwrap()
            .content,
        "one"
    );
    assert_eq!(
        list_at(&state_path, &roots, "vendor.one", Some("shared")).unwrap(),
        vec!["shared/file"]
    );
    remove_with_version_at(&state_path, &roots, "vendor.one", "shared/file", None).unwrap();
    assert!(
        read_text_at(&state_path, &roots, "vendor.one", "shared/file")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        read_text_at(&state_path, &roots, "vendor.two", "shared/file")
            .unwrap()
            .unwrap()
            .content,
        "two"
    );
}

#[test]
fn invalid_or_unwritable_selection_never_falls_back() {
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    enabled_state(&state_path, "vendor.plugin");
    let roots = roots(&scratch);
    let file = scratch.path("not-a-directory");
    std::fs::write(&file, "x").unwrap();
    let result = select_location_at(
        &state_path,
        &roots,
        "vendor.plugin",
        StorageLocationSelection {
            kind: StorageLocationKind::Custom,
            path: Some(file.to_string_lossy().into()),
        },
    );
    assert!(result.is_err());
    assert_eq!(
        get_location_at(&state_path, &roots, "vendor.plugin")
            .unwrap()
            .kind,
        StorageLocationKind::Data
    );
    assert!(!roots.data.exists());
}

#[test]
fn remove_honors_optional_cas() {
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    let roots = roots(&scratch);
    let WriteResult::Written { version } =
        write_text_at(&state_path, &roots, id, "doc", "one", None).unwrap()
    else {
        panic!("initial write conflicted")
    };
    let conflict = remove_with_version_at(&state_path, &roots, id, "doc", Some("stale")).unwrap();
    assert!(matches!(
        conflict,
        RemoveResult::Conflict {
            current_version: Some(_)
        }
    ));
    assert!(read_text_at(&state_path, &roots, id, "doc")
        .unwrap()
        .is_some());
    let removed = remove_with_version_at(&state_path, &roots, id, "doc", Some(&version)).unwrap();
    assert!(matches!(removed, RemoveResult::Removed));
    assert!(read_text_at(&state_path, &roots, id, "doc")
        .unwrap()
        .is_none());
}

#[cfg(unix)]
#[test]
fn symlink_escape_is_rejected() {
    use std::os::unix::fs::symlink;
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    let roots = roots(&scratch);
    let root = roots.data.join("plugin-data").join(id);
    std::fs::create_dir_all(&root).unwrap();
    let outside = scratch.path("outside");
    std::fs::create_dir_all(&outside).unwrap();
    symlink(&outside, root.join("link")).unwrap();
    assert!(write_text_at(&state_path, &roots, id, "link/escape", "bad", None).is_err());
    assert!(!outside.join("escape").exists());
}

/// H8b: removing a document must take its rolling `.bak` with it, and a
/// rejected CAS must leave both files untouched.
#[test]
fn remove_also_deletes_the_rolling_backup() {
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    let roots = roots(&scratch);
    let root = roots.data.join("plugin-data").join(id);
    let WriteResult::Written { version: first } =
        write_text_at(&state_path, &roots, id, "state/doc.json", "one", None).unwrap()
    else {
        panic!("initial write conflicted")
    };
    let WriteResult::Written { version: second } = write_text_at(
        &state_path,
        &roots,
        id,
        "state/doc.json",
        "two",
        Some(first),
    )
    .unwrap() else {
        panic!("fresh write conflicted")
    };
    assert!(root.join("state/doc.json.bak").exists());

    let conflict =
        remove_with_version_at(&state_path, &roots, id, "state/doc.json", Some("stale")).unwrap();
    assert!(matches!(conflict, RemoveResult::Conflict { .. }));
    assert!(root.join("state/doc.json").exists());
    assert!(root.join("state/doc.json.bak").exists());

    let removed =
        remove_with_version_at(&state_path, &roots, id, "state/doc.json", Some(&second)).unwrap();
    assert!(matches!(removed, RemoveResult::Removed));
    assert!(!root.join("state/doc.json").exists());
    assert!(
        !root.join("state/doc.json.bak").exists(),
        "backup survived removal"
    );
    assert!(list_at(&state_path, &roots, id, None).unwrap().is_empty());

    // Removing an already-gone document is a no-op, not a resurrection.
    let again = remove_with_version_at(&state_path, &roots, id, "state/doc.json", None).unwrap();
    assert!(matches!(again, RemoveResult::Removed));
    assert!(read_text_at(&state_path, &roots, id, "state/doc.json")
        .unwrap()
        .is_none());
}

/// H11: a reparse point inside the root is refused by every operation,
/// and nothing outside the root is ever touched.
#[test]
fn reparse_point_inside_the_root_is_refused_everywhere() {
    use crate::plugins::test_support::create_dir_link;
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    let roots = roots(&scratch);
    let root = roots.data.join("plugin-data").join(id);
    std::fs::create_dir_all(&root).unwrap();
    let outside = scratch.path("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("escape"), "secret").unwrap();
    assert!(
        create_dir_link(&root.join("link"), &outside),
        "could not create a directory link"
    );

    let error = write_text_at(&state_path, &roots, id, "link/escape", "bad", None).unwrap_err();
    assert!(error.contains("reparse point"), "unexpected: {error}");
    assert_eq!(
        std::fs::read_to_string(outside.join("escape")).unwrap(),
        "secret"
    );
    assert!(!outside.join("escape.bak").exists());

    assert!(read_text_at(&state_path, &roots, id, "link/escape").is_err());
    assert!(list_at(&state_path, &roots, id, None).is_err());
    assert!(remove_with_version_at(&state_path, &roots, id, "link/escape", None).is_err());
    assert!(remove_with_version_at(&state_path, &roots, id, "link", None).is_err());
    assert_eq!(
        std::fs::read_to_string(outside.join("escape")).unwrap(),
        "secret"
    );
}

/// H11: uninstall deletion must scan for reparse points and refuse before
/// removing anything.
#[test]
fn uninstall_deletion_refuses_to_cross_a_reparse_point() {
    use crate::plugins::test_support::create_dir_link;
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    let roots = roots(&scratch);
    let root = roots.data.join("plugin-data").join(id);
    write_text_at(&state_path, &roots, id, "state/doc.json", "one", None).unwrap();
    let outside = scratch.path("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep"), "keep").unwrap();
    assert!(
        create_dir_link(&root.join("escape"), &outside),
        "could not create a directory link"
    );

    let guard = lock_documents_at(&state_path, id, Some(&roots)).unwrap();
    let error = delete_plugin_documents(&guard).unwrap_err();
    assert!(error.contains("reparse point"), "unexpected: {error}");
    assert!(
        root.join("state/doc.json").exists(),
        "documents were removed anyway"
    );
    assert!(outside.join("keep").exists());
}
