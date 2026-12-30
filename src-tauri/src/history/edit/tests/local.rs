use super::*;

#[test]
fn stale_editor_versions_reject_appends_and_same_size_changes_without_touching_backup() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.path("sid-one.jsonl");
    let original = omp_text("sid-one", "before");
    std::fs::write(&path, &original).unwrap();
    register(&db, "omp", "sid-one", &path);
    let opened = read_local(&db, "omp", "sid-one").unwrap();
    let backup = scratch.path("sid-one.jsonl.ccgui-backup");
    std::fs::write(&backup, b"previous backup").unwrap();
    let opened_modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    for current in [
        format!("{original}{{\"type\":\"message\"}}\n"),
        omp_text("sid-one", "newest"),
    ] {
        std::fs::write(&path, &current).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(opened_modified))
            .unwrap();
        let error = write_local_document(
            &db,
            "omp",
            "sid-one",
            omp_text("sid-one", "edited"),
            &opened.version,
        )
        .err()
        .unwrap();
        assert!(error.contains(SESSION_EDIT_CONFLICT), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), current);
        assert_eq!(std::fs::read(&backup).unwrap(), b"previous backup");
    }
}

#[test]
fn native_saves_return_reusable_versions_and_exact_previous_bytes() {
    let scratch = Scratch::new();
    let db = scratch.db();
    for engine in ["omp", "dsh"] {
        let path = scratch.path(if engine == "dsh" {
            "session.v3.jsonl.zstd"
        } else {
            "sid-one.jsonl"
        });
        let before = omp_text("sid-one", "before");
        let bytes = if engine == "dsh" {
            zstd::stream::encode_all(before.as_bytes(), 1).unwrap()
        } else {
            before.into_bytes()
        };
        std::fs::write(&path, &bytes).unwrap();
        register(&db, engine, "sid-one", &path);
        let opened = read_local(&db, engine, "sid-one").unwrap();
        assert_eq!(opened.version, document_version(&bytes));
        let saved = write_local_document(
            &db,
            engine,
            "sid-one",
            omp_text("sid-one", "first edit"),
            &opened.version,
        )
        .unwrap();
        let backup = path.with_file_name(format!(
            "{}.ccgui-backup",
            path.file_name().unwrap().to_str().unwrap()
        ));
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
        let first_bytes = std::fs::read(&path).unwrap();
        assert_eq!(saved.version, document_version(&first_bytes));
        write_local_document(
            &db,
            engine,
            "sid-one",
            omp_text("sid-one", "second edit"),
            &saved.version,
        )
        .unwrap();
        assert_eq!(std::fs::read(&backup).unwrap(), first_bytes);
        let current = std::fs::read(&path).unwrap();
        assert!(write_local_document(
            &db,
            engine,
            "sid-one",
            omp_text("sid-one", "missing token"),
            ""
        )
        .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), current);
    }
}

/// Editing an OpenCode tree part leaves the session metadata (the parse
/// cache's stat key) untouched; a later ordinary history load must still
/// show the saved text rather than the parse cached before the save.
#[test]
fn local_save_drops_the_cached_history_parse_of_its_source() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let storage = scratch.path("storage");
    let session = storage.join("session/project/ses_edit.json");
    for (path, value) in [
        (
            session.clone(),
            serde_json::json!({"id":"ses_edit","projectID":"project","directory":"/fixture"}),
        ),
        (
            storage.join("message/ses_edit/msg_a.json"),
            serde_json::json!({"id":"msg_a","sessionID":"ses_edit","role":"assistant","time":{"created":1}}),
        ),
        (
            storage.join("part/msg_a/prt_a.json"),
            serde_json::json!({"id":"prt_a","sessionID":"ses_edit","messageID":"msg_a","type":"text","text":"before"}),
        ),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    }
    register(&db, "opencode", "ses_edit", &session);
    let assistant = |page: crate::history::reader::SessionPage| {
        page.messages
            .into_iter()
            .find(|row| row.role == "assistant")
            .unwrap()
            .text
    };
    let load = || {
        crate::history::reader::load_session_page_blocking(
            &db, "opencode", "ses_edit", None, None, false,
        )
        .unwrap()
    };
    assert_eq!(assistant(load()), "before");
    let opened = read_local(&db, "opencode", "ses_edit").unwrap();
    let mut view: Value = serde_json::from_str(&opened.text).unwrap();
    view["messages"][0]["parts"][0]["text"] = serde_json::json!("after!");
    let metadata_stat = crate::history::stat_signature(&session);
    db.0.lock()
        .execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES('stat_signature', 'before-save')",
            [],
        )
        .unwrap();
    write_local_document(
        &db,
        "opencode",
        "ses_edit",
        view.to_string(),
        &opened.version,
    )
    .unwrap();
    assert_eq!(crate::history::stat_signature(&session), metadata_stat);
    assert_eq!(assistant(load()), "after!");
    // The sidebar/search row is re-summarized by the next scan, not reused.
    let conn = db.0.lock();
    let indexed: i64 = conn
        .query_row(
            "SELECT file_mtime_ms FROM sessions WHERE engine='opencode' AND session_id='ses_edit'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(indexed, -1);
    assert!(conn
        .query_row(
            "SELECT value FROM meta WHERE key='stat_signature'",
            [],
            |r| r.get::<_, String>(0)
        )
        .is_err());
}

#[test]
fn recompressed_source_conflicts_even_when_editable_text_is_unchanged() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.path("session.v3.jsonl.zstd");
    let text = omp_text("sid-one", &"native bytes".repeat(1000));
    let original = zstd::stream::encode_all(text.as_bytes(), 1).unwrap();
    std::fs::write(&path, &original).unwrap();
    register(&db, "dsh", "sid-one", &path);
    let opened = read_local(&db, "dsh", "sid-one").unwrap();
    let mut changed = original;
    changed.extend(zstd::stream::encode_all(&b""[..], 1).unwrap());
    std::fs::write(&path, &changed).unwrap();
    assert_eq!(read_local(&db, "dsh", "sid-one").unwrap().text, text);
    assert!(
        write_local_document(&db, "dsh", "sid-one", text, &opened.version)
            .err()
            .unwrap()
            .contains(SESSION_EDIT_CONFLICT)
    );
    assert_eq!(std::fs::read(&path).unwrap(), changed);
}

#[test]
fn backup_failure_blocks_native_save_and_agy_is_not_editable() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.path("sid-one.jsonl");
    let original = omp_text("sid-one", "before");
    std::fs::write(&path, &original).unwrap();
    register(&db, "omp", "sid-one", &path);
    let opened = read_local(&db, "omp", "sid-one").unwrap();
    std::fs::create_dir(scratch.path("sid-one.jsonl.ccgui-backup")).unwrap();
    assert!(write_local_document(
        &db,
        "omp",
        "sid-one",
        omp_text("sid-one", "edit"),
        &opened.version
    )
    .is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    assert!(validate_engine("agy").is_err());
}

#[test]
fn backup_security_failure_precedes_transcript_write_and_publication() {
    let scratch = Scratch::new();
    let source = scratch.path("aggregate.json");
    let backup = scratch.path("aggregate.json.ccgui-backup");
    std::fs::write(&backup, b"previous secured backup").unwrap();
    let error = stage_backup(&backup, b"private transcript", |staged| {
        assert_eq!(staged.metadata().unwrap().len(), 0);
        Err("cannot secure native ACL".into())
    })
    .unwrap_err();
    assert_eq!(error, "cannot secure native ACL");
    assert_eq!(std::fs::read(&backup).unwrap(), b"previous secured backup");
    assert!(!source.exists());
    assert_eq!(std::fs::read_dir(&scratch.0).unwrap().count(), 1);
}

/// Darwin reports a file without an extended ACL as ENOENT from acl_get_fd;
/// that is the private state, not a failure (every OpenCode save failed).
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn private_backup_accepts_a_file_without_an_extended_acl() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new();
    let source = scratch.path("aggregate.json");
    preserve_private_backup(&source, b"private transcript", BackupName::Beside).unwrap();
    let backup = scratch.path("aggregate.json.ccgui-backup");
    assert_eq!(std::fs::read(&backup).unwrap(), b"private transcript");
    assert_eq!(
        std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
        0o600
    );
    preserve_private_backup(&source, b"next", BackupName::Hidden).unwrap();
    assert_eq!(
        std::fs::read(scratch.path(".aggregate.json.ccgui-backup")).unwrap(),
        b"next"
    );
}

#[cfg(unix)]
#[test]
fn backup_rejects_symlink_and_retains_private_access() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let scratch = Scratch::new();
    let source = scratch.path("private.jsonl");
    std::fs::write(&source, b"private bytes").unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o600)).unwrap();
    preserve_backup(&source, b"private bytes", BackupName::Beside).unwrap();
    let backup = scratch.path("private.jsonl.ccgui-backup");
    assert_eq!(
        std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
        0o600
    );
    std::fs::remove_file(&backup).unwrap();
    let unrelated = scratch.path("unrelated");
    std::fs::write(&unrelated, b"untouched").unwrap();
    symlink(&unrelated, &backup).unwrap();
    assert!(preserve_backup(&source, b"private bytes", BackupName::Beside).is_err());
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"untouched");
}

#[test]
fn raw_complete_document_over_one_mib_roundtrips_native_filename() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.path("2026-10-22T12-00-00_sid-one.jsonl");
    let before = omp_text("sid-one", &"汉🦀".repeat(200_000));
    assert!(before.len() > 1024 * 1024);
    std::fs::write(&path, &before).unwrap();
    register(&db, "omp", "sid-one", &path);
    let document = read_local(&db, "omp", "sid-one").unwrap();
    assert_eq!(document.text, before);
    assert_eq!(document.name, "2026-10-22T12-00-00_sid-one.jsonl");
    assert_eq!(document.path, path.to_string_lossy());
    let after = omp_text("sid-one", &"changed\n汉🦀".repeat(100_000));
    let saved = write_local_document(&db, "omp", "sid-one", after, &document.version).unwrap();
    let after = saved.text;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), after);
    assert_eq!(read_local(&db, "omp", "sid-one").unwrap().text, after);
}

#[test]
fn external_editor_resolves_oversized_registered_source_without_reading_a_prefix() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.path("2026-10-22T12-00-00_sid-one.jsonl");
    let original = omp_text("sid-one", "汉🦀 original");
    std::fs::write(&path, &original).unwrap();
    let size = MAX_SESSION_DOCUMENT_BYTES + 1;
    OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(size)
        .unwrap();
    register(&db, "omp", "sid-one", &path);
    assert!(read_local(&db, "omp", "sid-one")
        .err()
        .unwrap()
        .contains("64 MiB"));
    assert_eq!(external_text_source(&db, "omp", "sid-one").unwrap(), path);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), size);
    let mut prefix = vec![0; original.len()];
    File::open(&path).unwrap().read_exact(&mut prefix).unwrap();
    assert_eq!(prefix, original.as_bytes());
    assert!(external_text_source(&db, "codex", "sid-one").is_err());
    assert!(external_text_source(&db, "omp", "../sid-one").is_err());
    std::fs::remove_file(&path).unwrap();
    assert!(external_text_source(&db, "omp", "sid-one").is_err());
    assert!(!path.exists());
}

#[test]
fn external_text_editor_rejects_compressed_and_database_storage() {
    let scratch = Scratch::new();
    let db = scratch.db();
    for engine in ["dsh", "opencode"] {
        assert!(external_text_source(&db, engine, "sid-one")
            .unwrap_err()
            .contains("not a text editor"));
    }
    assert!(external_text_source(&db, "agy", "sid-one").is_err());
}

#[test]
fn dsh_complete_document_recompresses_original_source() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.path("session.v3.jsonl.zstd");
    let before = omp_text("sid-one", &"before".repeat(220_000));
    std::fs::write(
        &path,
        zstd::stream::encode_all(before.as_bytes(), 3).unwrap(),
    )
    .unwrap();
    register(&db, "dsh", "sid-one", &path);
    let document = read_local(&db, "dsh", "sid-one").unwrap();
    assert_eq!(document.name, "session.v3.jsonl");
    assert_eq!(document.text, before);
    assert_eq!(document.path, path.to_string_lossy());
    let after = omp_text("sid-one", "edited 汉🦀");
    write_local(&db, "dsh", "sid-one", &after).unwrap();
    assert_eq!(
        zstd::stream::decode_all(std::fs::File::open(&path).unwrap()).unwrap(),
        after.as_bytes()
    );
}

#[test]
fn missing_wrong_engine_invalid_id_never_create_source() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.path("missing.jsonl");
    register(&db, "omp", "sid-one", &path);
    assert!(read_local(&db, "omp", "sid-one").is_err());
    assert!(write_local(&db, "omp", "sid-one", &omp_text("sid-one", "x")).is_err());
    assert!(!path.exists());
    assert!(read_local(&db, "codex", "sid-one").is_err());
    for sid in ["", "..", "../sid-one", "C:\\sid", "bad\u{1f}id", "bad\n"] {
        assert!(validate_session_id(sid).is_err(), "{sid:?}");
    }
    assert!(read_local(&db, "unknown", "sid-one").is_err());
}

#[test]
fn corrupt_compressed_source_and_native_permissions_are_explicit_errors() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.path("session.v3.jsonl.zstd");
    std::fs::write(&path, b"not a zstd frame").unwrap();
    register(&db, "dsh", "sid-one", &path);
    assert!(read_local(&db, "dsh", "sid-one").is_err());
    assert!(write_local(&db, "dsh", "sid-one", &omp_text("sid-one", "edit")).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"not a zstd frame");
}
