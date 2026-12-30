use super::*;

#[test]
fn custom_locations_under_a_denied_root_are_refused() {
    // $HOME is process-global and other tests steer it behind this lock;
    // hold it so the deny check sees the real (restored) home.
    let _home_lock = crate::paths::HOME_ENV_LOCK.lock();
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    let roots = roots(&scratch);
    let Some(home) = dirs::home_dir() else { return };
    // The deny check runs before probe_writable, so $HOME is refused
    // without writing a probe file into it.
    let error = select_location_at(
        &state_path,
        &roots,
        id,
        StorageLocationSelection {
            kind: StorageLocationKind::Custom,
            path: Some(home.to_string_lossy().into()),
        },
    )
    .unwrap_err();
    assert!(
        error.contains("sensitive storage location"),
        "unexpected error: {error}"
    );
    // A missing tail under a denied root is refused through its existing
    // prefix and is never created.
    let nested = home.join(".ssh").join("nested-not-there");
    let error = select_location_at(
        &state_path,
        &roots,
        id,
        StorageLocationSelection {
            kind: StorageLocationKind::Custom,
            path: Some(nested.to_string_lossy().into()),
        },
    )
    .unwrap_err();
    assert!(
        error.contains("sensitive storage location"),
        "unexpected error: {error}"
    );
    assert!(!nested.exists());
}

#[test]
fn roots_are_lazy_and_location_table_is_plugin_isolated() {
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    enabled_state(&state_path, "vendor.one");
    let roots = roots(&scratch);
    assert_eq!(
        get_location_at(&state_path, &roots, "vendor.one")
            .unwrap()
            .kind,
        StorageLocationKind::Data
    );
    assert!(!roots.data.exists());

    let selected = select_location_at(
        &state_path,
        &roots,
        "vendor.one",
        StorageLocationSelection {
            kind: StorageLocationKind::Custom,
            path: Some(scratch.path("chosen").to_string_lossy().into()),
        },
    )
    .unwrap();
    assert_eq!(
        PathBuf::from(selected.display_path),
        scratch
            .path("chosen")
            .join("plugin-data")
            .join("vendor.one")
    );
    assert!(scratch.path("chosen").is_dir());
    assert!(!scratch.path("chosen/plugin-data/vendor.one").exists());
}

#[test]
fn selecting_custom_moves_the_existing_document_tree() {
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    let roots = roots(&scratch);
    write_text_at(
        &state_path,
        &roots,
        id,
        "state/nested/doc.json",
        "document",
        None,
    )
    .unwrap();
    let old_root = plugin_root(&roots.data, id);
    let custom = scratch.path("custom");

    let selected = select_location_at(
        &state_path,
        &roots,
        id,
        StorageLocationSelection {
            kind: StorageLocationKind::Custom,
            path: Some(custom.to_string_lossy().into_owned()),
        },
    )
    .unwrap();

    let new_root = plugin_root(&custom, id);
    assert_eq!(PathBuf::from(selected.display_path), new_root);
    assert_eq!(
        std::fs::read_to_string(new_root.join("state/nested/doc.json")).unwrap(),
        "document"
    );
    assert!(!old_root.exists(), "old canonical root remained visible");
}

#[test]
fn non_identical_target_conflicts_without_mutating_either_root_or_selection() {
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    let roots = roots(&scratch);
    write_text_at(&state_path, &roots, id, "doc", "old", None).unwrap();
    let old_root = plugin_root(&roots.data, id);
    let custom = scratch.path("custom");
    let target_root = plugin_root(&custom, id);
    std::fs::create_dir_all(&target_root).unwrap();
    std::fs::write(target_root.join("doc"), "different").unwrap();

    let error = select_location_at(
        &state_path,
        &roots,
        id,
        StorageLocationSelection {
            kind: StorageLocationKind::Custom,
            path: Some(custom.to_string_lossy().into_owned()),
        },
    )
    .unwrap_err();

    assert!(error.contains("conflict"), "unexpected error: {error}");
    assert_eq!(
        get_location_at(&state_path, &roots, id).unwrap().kind,
        StorageLocationKind::Data
    );
    assert_eq!(
        std::fs::read_to_string(old_root.join("doc")).unwrap(),
        "old"
    );
    assert_eq!(
        std::fs::read_to_string(target_root.join("doc")).unwrap(),
        "different"
    );
}

#[test]
fn identical_existing_target_is_accepted() {
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    let roots = roots(&scratch);
    write_text_at(&state_path, &roots, id, "nested/doc", "same", None).unwrap();
    let old_root = plugin_root(&roots.data, id);
    let custom = scratch.path("custom");
    let target_root = plugin_root(&custom, id);
    std::fs::create_dir_all(target_root.join("nested")).unwrap();
    std::fs::write(target_root.join("nested/doc"), "same").unwrap();

    select_location_at(
        &state_path,
        &roots,
        id,
        StorageLocationSelection {
            kind: StorageLocationKind::Custom,
            path: Some(custom.to_string_lossy().into_owned()),
        },
    )
    .unwrap();

    assert_eq!(
        get_location_at(&state_path, &roots, id).unwrap().kind,
        StorageLocationKind::Custom
    );
    assert_eq!(
        std::fs::read_to_string(target_root.join("nested/doc")).unwrap(),
        "same"
    );
    assert!(!old_root.exists());
}

#[test]
fn state_write_failure_restores_each_old_selection_and_canonical_root() {
    for old_kind in [
        StorageLocationKind::Data,
        StorageLocationKind::Program,
        StorageLocationKind::Custom,
    ] {
        let scratch = Scratch::new();
        let state_path = scratch.path("plugins.json");
        let id = "vendor.plugin";
        enabled_state(&state_path, id);
        let roots = roots(&scratch);
        let old_custom = scratch.path("old-custom");
        if old_kind != StorageLocationKind::Data {
            select_location_at(
                &state_path,
                &roots,
                id,
                StorageLocationSelection {
                    kind: old_kind,
                    path: (old_kind == StorageLocationKind::Custom)
                        .then(|| old_custom.to_string_lossy().into_owned()),
                },
            )
            .unwrap();
        }
        write_text_at(&state_path, &roots, id, "doc", "preserve", None).unwrap();
        let old_base = match old_kind {
            StorageLocationKind::Data => roots.data.clone(),
            StorageLocationKind::Program => roots.program.clone(),
            StorageLocationKind::Custom => old_custom,
        };
        let old_root = plugin_root(&old_base, id);
        let new_base = scratch.path("new-custom");
        std::fs::create_dir_all(plugin_root(&new_base, id)).unwrap();

        let error = select_location_at_with_writer(
            &state_path,
            &roots,
            id,
            StorageLocationSelection {
                kind: StorageLocationKind::Custom,
                path: Some(new_base.to_string_lossy().into_owned()),
            },
            |_, _| Err("simulated state write failure".into()),
        )
        .unwrap_err();

        assert!(error.contains("simulated state write failure"));
        let selected = get_location_at(&state_path, &roots, id).unwrap();
        assert_eq!(selected.kind, old_kind);
        assert_eq!(PathBuf::from(selected.display_path), old_root);
        assert_eq!(
            std::fs::read_to_string(old_root.join("doc")).unwrap(),
            "preserve"
        );
        let restored_target = plugin_root(&new_base, id);
        assert!(restored_target.is_dir());
        assert!(std::fs::read_dir(restored_target).unwrap().next().is_none());
    }
}

#[test]
fn writes_and_removes_wait_for_location_migration() {
    use std::sync::mpsc;
    use std::time::Duration;

    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    let roots = roots(&scratch);
    write_text_at(&state_path, &roots, id, "remove", "old", None).unwrap();
    let old_root = plugin_root(&roots.data, id);
    let custom = scratch.path("custom");
    let target_root = plugin_root(&custom, id);
    let (persist_entered_tx, persist_entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let migration_state = state_path.clone();
    let migration_roots = roots.clone();
    let migration_custom = custom.clone();
    let migration = std::thread::spawn(move || {
        select_location_at_with_writer(
            &migration_state,
            &migration_roots,
            id,
            StorageLocationSelection {
                kind: StorageLocationKind::Custom,
                path: Some(migration_custom.to_string_lossy().into_owned()),
            },
            |path, state| {
                persist_entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                crate::plugins::state::write_state(path, state)
            },
        )
    });
    persist_entered_rx.recv().unwrap();

    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let write_state = state_path.clone();
    let write_roots = roots.clone();
    let write_finished = finished_tx.clone();
    let writer = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        let result = write_text_at(&write_state, &write_roots, id, "written", "new", None);
        write_finished.send(()).unwrap();
        result
    });
    started_rx.recv().unwrap();
    assert!(finished_rx
        .recv_timeout(Duration::from_millis(100))
        .is_err());

    let (remove_started_tx, remove_started_rx) = mpsc::channel();
    let remove_state = state_path.clone();
    let remove_roots = roots.clone();
    let remover = std::thread::spawn(move || {
        remove_started_tx.send(()).unwrap();
        let result = remove_with_version_at(&remove_state, &remove_roots, id, "remove", None);
        finished_tx.send(()).unwrap();
        result
    });
    remove_started_rx.recv().unwrap();
    assert!(finished_rx
        .recv_timeout(Duration::from_millis(100))
        .is_err());

    release_tx.send(()).unwrap();
    migration.join().unwrap().unwrap();
    writer.join().unwrap().unwrap();
    assert!(matches!(
        remover.join().unwrap().unwrap(),
        RemoveResult::Removed
    ));
    assert!(!old_root.exists());
    assert_eq!(
        std::fs::read_to_string(target_root.join("written")).unwrap(),
        "new"
    );
    assert!(!target_root.join("remove").exists());
}

#[test]
fn location_migration_refuses_reparse_content() {
    use crate::plugins::test_support::create_dir_link;

    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    let roots = roots(&scratch);
    let old_root = plugin_root(&roots.data, id);
    std::fs::create_dir_all(&old_root).unwrap();
    let outside = scratch.path("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep"), "keep").unwrap();
    assert!(create_dir_link(&old_root.join("link"), &outside));

    let error = select_location_at(
        &state_path,
        &roots,
        id,
        StorageLocationSelection {
            kind: StorageLocationKind::Custom,
            path: Some(scratch.path("custom").to_string_lossy().into_owned()),
        },
    )
    .unwrap_err();

    assert!(error.contains("reparse point"), "unexpected error: {error}");
    assert_eq!(
        get_location_at(&state_path, &roots, id).unwrap().kind,
        StorageLocationKind::Data
    );
    assert!(old_root.exists());
    assert_eq!(
        std::fs::read_to_string(outside.join("keep")).unwrap(),
        "keep"
    );
}
