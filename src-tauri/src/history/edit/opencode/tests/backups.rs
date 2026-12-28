use super::*;

#[test]
fn opencode_backups_restore_edits_through_a_fresh_editor_and_rotate_once() {
    let scratch = Scratch::new();
    let tree = tree_fixture(&scratch);
    let database = db_fixture(&scratch);
    for path in [&tree, &database] {
        let (original, version) = read(path, "ses_one").unwrap();
        let backup = if path == &tree {
            tree_backup_path(&path.with_extension("ccgui-session.json"))
        } else {
            db_backup_path(&db_backup_source(&scratch.0.join("opencode.db"), "ses_one"))
        };
        let mut view: Value = serde_json::from_str(&original).unwrap();
        view["session"]["title"] = json!("saved edit");
        let (saved, _) = write(path, "ses_one", &view.to_string(), &version).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        assert_eq!(
            write(path, "ses_one", &original, &version).unwrap_err(),
            crate::history::edit::SESSION_EDIT_CONFLICT
        );
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        let (_, fresh_version) = read(path, "ses_one").unwrap();
        let (restored, _) = write(
            path,
            "ses_one",
            &std::fs::read_to_string(&backup).unwrap(),
            &fresh_version,
        )
        .unwrap();
        assert_eq!(restored, original);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), saved);
    }
    assert!(!scratch.0.join("opencode.db.ccgui-backup").exists());
    assert!(!db_backup_path(&db_backup_source(
        &scratch.0.join("opencode.db"),
        "ses_other"
    ))
    .exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn aggregate_backups_do_not_inherit_broad_metadata_or_parent_access() {
    use std::fs::File;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let scratch = Scratch::new();
    let tree = tree_fixture(&scratch);
    let database = db_fixture(&scratch);
    let native_database = scratch.0.join("opencode.db");
    let private_directory = scratch.0.join("storage/message/ses_one");
    let private_message = private_directory.join("msg_one.json");
    std::fs::set_permissions(&private_directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&private_message, std::fs::Permissions::from_mode(0o600)).unwrap();
    for source in [&tree, &native_database] {
        std::fs::set_permissions(source, std::fs::Permissions::from_mode(0o644)).unwrap();
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            // The named user grant is inherited even when mode masks hide
            // it; removing the ACL, not chmod alone, makes it private.
            let mut acl = 2u32.to_le_bytes().to_vec();
            for (tag, permissions, id) in [
                (1u16, 7u16, u32::MAX),
                (2, 7, unsafe { libc::geteuid() } + 1),
                (4, 7, u32::MAX),
                (16, 7, u32::MAX),
                (32, 7, u32::MAX),
            ] {
                acl.extend(tag.to_le_bytes());
                acl.extend(permissions.to_le_bytes());
                acl.extend(id.to_le_bytes());
            }
            let parent = File::open(source.parent().unwrap()).unwrap();
            let name = b"system.posix_acl_default\0";
            assert_eq!(
                unsafe {
                    libc::fsetxattr(
                        parent.as_raw_fd(),
                        name.as_ptr().cast(),
                        acl.as_ptr().cast(),
                        acl.len(),
                        0,
                    )
                },
                0
            );
        }
        #[cfg(target_os = "macos")]
        {
            let status = std::process::Command::new("/bin/chmod")
                .args([
                    "+a",
                    "everyone allow read,write,file_inherit,directory_inherit",
                ])
                .arg(source.parent().unwrap())
                .status()
                .unwrap();
            assert!(status.success());
        }
    }
    let other = scratch.0.join("storage/part/msg_other/prt_other.json");
    let other_bytes = std::fs::read(&other).unwrap();
    for path in [&tree, &database] {
        let (original, version) = read(path, "ses_one").unwrap();
        let backup = if path == &tree {
            tree_backup_path(&tree.with_extension("ccgui-session.json"))
        } else {
            db_backup_path(&db_backup_source(&native_database, "ses_one"))
        };
        let mut view: Value = serde_json::from_str(&original).unwrap();
        view["session"]["title"] = json!("private aggregate");
        let (saved, fresh_version) = write(path, "ses_one", &view.to_string(), &version).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        let security = std::fs::metadata(&backup).unwrap();
        assert_eq!(security.uid(), unsafe { libc::geteuid() });
        assert_eq!(security.permissions().mode() & 0o777, 0o600);
        #[cfg(target_os = "linux")]
        assert_eq!(
            crate::history::edit::linux_access_acl(&File::open(&backup).unwrap()).unwrap(),
            None
        );
        #[cfg(target_os = "macos")]
        crate::history::edit::check_private_macos_acl(&File::open(&backup).unwrap()).unwrap();
        assert_eq!(
            write(path, "ses_one", &original, &fresh_version).unwrap().0,
            original
        );
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), saved);
        #[cfg(target_os = "linux")]
        assert_eq!(
            crate::history::edit::linux_access_acl(&File::open(&backup).unwrap()).unwrap(),
            None
        );
    }
    assert_eq!(std::fs::read(&other).unwrap(), other_bytes);
    assert!(!tree_backup_path(&tree.with_file_name("ses_other.ccgui-session.json")).exists());
    assert!(!db_backup_path(&db_backup_source(&native_database, "ses_other")).exists());
}

#[test]
fn opencode_tree_backs_up_exact_changed_and_deleted_native_bytes_only() {
    let scratch = Scratch::new();
    let path = tree_fixture(&scratch);
    let changed = scratch.0.join("storage/part/msg_one/prt_one.json");
    let deleted = scratch.0.join("storage/part/msg_one/prt_two.json");
    let changed_bytes = std::fs::read(&changed).unwrap();
    let deleted_bytes = std::fs::read(&deleted).unwrap();
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut view: Value = serde_json::from_str(&text).unwrap();
    view["messages"][0]["parts"][0]["text"] = json!("new text");
    view["messages"][0]["parts"].as_array_mut().unwrap().pop();
    write(&path, "ses_one", &view.to_string(), &version).unwrap();
    assert_eq!(
        std::fs::read(tree_backup_path(&changed)).unwrap(),
        changed_bytes
    );
    assert_eq!(
        std::fs::read(tree_backup_path(&deleted)).unwrap(),
        deleted_bytes
    );
    assert!(!deleted.exists());
    assert!(!tree_backup_path(&path).exists());
    assert!(!tree_backup_path(&scratch.0.join("storage/part/msg_other/prt_other.json")).exists());
}

#[test]
fn opencode_backup_failure_blocks_native_mutation() {
    for aggregate in [false, true] {
        let scratch = Scratch::new();
        let tree = tree_fixture(&scratch);
        let database = db_fixture(&scratch);
        for path in [&tree, &database] {
            let (text, version) = read(path, "ses_one").unwrap();
            let backup = if path == &tree {
                tree_backup_path(&if aggregate {
                    path.with_extension("ccgui-session.json")
                } else {
                    path.to_path_buf()
                })
            } else {
                db_backup_path(&db_backup_source(&scratch.0.join("opencode.db"), "ses_one"))
            };
            std::fs::create_dir(&backup).unwrap();
            let mut view: Value = serde_json::from_str(&text).unwrap();
            view["session"]["title"] = json!("must not persist");
            assert!(write(path, "ses_one", &view.to_string(), &version).is_err());
            assert_eq!(read(path, "ses_one").unwrap(), (text, version));
        }
    }
}

#[test]
fn opencode_reordered_documents_keep_native_canonical_versions() {
    let scratch = Scratch::new();
    let tree = tree_fixture(&scratch);
    let database = db_fixture(&scratch);
    for path in [&tree, &database] {
        let (text, version) = read(path, "ses_one").unwrap();
        let mut view: Value = serde_json::from_str(&text).unwrap();
        view["messages"][0]["parts"]
            .as_array_mut()
            .unwrap()
            .reverse();
        let saved = write(path, "ses_one", &view.to_string(), &version).unwrap();
        assert_eq!(saved, (text, version));
        assert_eq!(read(path, "ses_one").unwrap(), saved);
    }
}

#[test]
fn opencode_same_size_native_edits_invalidate_versions() {
    let scratch = Scratch::new();
    let tree = tree_fixture(&scratch);
    let database = db_fixture(&scratch);
    for path in [&tree, &database] {
        let (text, version) = read(path, "ses_one").unwrap();
        if path == &tree {
            let native = scratch.0.join("storage/message/ses_one/msg_one.json");
            let before = std::fs::read_to_string(&native).unwrap();
            let after = before.replace("user", "tool");
            assert_eq!(before.len(), after.len());
            std::fs::write(native, after).unwrap();
        } else {
            let conn = Connection::open(scratch.0.join("opencode.db")).unwrap();
            conn.execute_batch(
                "UPDATE message SET data=replace(data,'user','tool') WHERE id='msg_one'",
            )
            .unwrap();
        }
        let current = read(path, "ses_one").unwrap();
        assert_ne!(current.1, version);
        assert_eq!(
            write(path, "ses_one", &text, &version).unwrap_err(),
            crate::history::edit::SESSION_EDIT_CONFLICT
        );
        assert_eq!(read(path, "ses_one").unwrap(), current);
    }
}

#[test]
fn opencode_deletion_backups_contain_the_complete_previous_session() {
    let scratch = Scratch::new();
    let tree = tree_fixture(&scratch);
    let database = db_fixture(&scratch);
    for path in [&tree, &database] {
        let (text, version) = read(path, "ses_one").unwrap();
        let mut view: Value = serde_json::from_str(&text).unwrap();
        view["messages"] = json!([]);
        let (_, fresh_version) = write(path, "ses_one", &view.to_string(), &version).unwrap();
        let backup = if path == &tree {
            tree_backup_path(&path.with_extension("ccgui-session.json"))
        } else {
            db_backup_path(&db_backup_source(&scratch.0.join("opencode.db"), "ses_one"))
        };
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), text);
        // Recovery does not grant the editor arbitrary insertion authority.
        assert!(write(path, "ses_one", &text, &fresh_version).is_err());
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), text);
        if path == &tree {
            for relative in [
                "message/ses_one/msg_one.json",
                "part/msg_one/prt_one.json",
                "part/msg_one/prt_two.json",
            ] {
                let native = scratch.0.join("storage").join(relative);
                assert!(!native.exists());
                let restored: Value =
                    serde_json::from_slice(&std::fs::read(tree_backup_path(&native)).unwrap())
                        .unwrap();
                assert_eq!(restored["sessionID"], "ses_one");
            }
        }
    }
}

/// OpenCode ≤1.1 `Storage.list` reads every non-hidden file under
/// `storage/` back as `<name minus 5 chars>.json`, and Session.list /
/// MessageV2 do not catch the failure: one visible backup hid the whole
/// project's sessions. Saves (and failed saves) leave only hidden extras.
#[test]
fn opencode_tree_save_leaves_only_json_records_in_native_storage() {
    let scratch = Scratch::new();
    let path = tree_fixture(&scratch);
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut view: Value = serde_json::from_str(&text).unwrap();
    view["session"]["title"] = json!("edited title");
    view["messages"][0]["parts"][0]["text"] = json!("edited");
    view["messages"][0]["parts"].as_array_mut().unwrap().pop();
    write(&path, "ses_one", &view.to_string(), &version).unwrap();
    assert!(tree_backup_path(&path).exists());
    assert!(tree_backup_path(&scratch.0.join("storage/part/msg_one/prt_two.json")).exists());
    let mut stack = vec![scratch.0.join("storage")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            assert!(
                name.starts_with('.') || name.ends_with(".json"),
                "OpenCode cannot read {}",
                path.display()
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn opencode_tree_rejects_symlinked_native_parts() {
    let scratch = Scratch::new();
    let path = tree_fixture(&scratch);
    let target = scratch.0.join("outside.json");
    std::fs::write(&target, "{\"text\":\"outside\"}").unwrap();
    let part = scratch.0.join("storage/part/msg_one/prt_one.json");
    std::fs::remove_file(&part).unwrap();
    std::os::unix::fs::symlink(&target, &part).unwrap();
    assert!(read(&path, "ses_one").is_err());
    assert_eq!(
        std::fs::read_to_string(target).unwrap(),
        "{\"text\":\"outside\"}"
    );
}
