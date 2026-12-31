use super::*;

#[test]
fn atomic_write_rejects_source_replaced_since_read() {
    let scratch = Scratch::new();
    let path = scratch.path("native.jsonl");
    std::fs::write(&path, b"original").unwrap();
    let original = regular_source(&path).unwrap();
    std::fs::write(&path, b"a new longer transcript").unwrap();
    assert!(atomic_write_existing_checked(&path, b"overwrite", &original, None).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"a new longer transcript");
}

#[test]
fn active_session_and_launch_reservations_fail_closed() {
    let processes = crate::engine::ProcessRegistry::default();
    assert!(processes.begin_session_edit("sid-one").is_ok());
    let entry = crate::engine::ChildEntry {
        child: None,
        pid: crate::engine::next_virtual_pid(),
        run_id: "run-one".into(),
        killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        reader_abort: Arc::new(std::sync::OnceLock::new()),
        stdin: None,
        questions: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        plans: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
    };
    processes.insert("sid-one".into(), entry.clone());
    assert!(processes.begin_session_edit("sid-one").is_err());
    assert!(processes.begin_session_edit("sid-two").is_ok());
    processes.remove_run_if_pid(&entry.run_id, entry.pid);
    let mut reservation = entry;
    reservation.pid = 0;
    processes.insert("launch-run".into(), reservation.clone());
    assert!(processes.begin_session_edit("sid-two").is_ok());
    processes.insert_alias("sid-two".into(), reservation);
    assert!(processes.begin_session_edit("sid-two").is_err());
    assert!(processes.begin_session_edit("sid-three").is_ok());
    // Release isolated virtual entries before registry teardown.
    processes.remove_run_if_pid("run-one", 0);
}

#[test]
fn source_filename_identity_and_remote_database_boundaries() {
    assert!(validate_source_shape("claude", "one", Path::new("two.jsonl")).is_err());
    assert!(validate_source_shape("omp", "one", Path::new("2026_one.jsonl")).is_ok());
    assert!(validate_source_shape("dsh", "one", Path::new("session.v03.jsonl.zstd")).is_err());
    assert!(
        validate_remote_path("opencode", "one", "/home/dev/opencode.db")
            .unwrap_err()
            .contains("unsupported")
    );
    assert!(
        validate_remote_path("agy", "one", "/home/dev/conversations/one.db")
            .unwrap_err()
            .contains("unsupported")
    );
}

#[test]
fn opencode_document_uses_physical_database_and_writes_only_selected_session() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let physical = scratch.path("opencode.db");
    let native = rusqlite::Connection::open(&physical).unwrap();
    native.execute_batch("CREATE TABLE session(id TEXT PRIMARY KEY,directory TEXT,title TEXT);
        CREATE TABLE message(id TEXT PRIMARY KEY,session_id TEXT,time_created INTEGER,data TEXT);
        CREATE TABLE part(id TEXT PRIMARY KEY,message_id TEXT,session_id TEXT,time_created INTEGER,data TEXT);
        INSERT INTO session VALUES('ses_one','/fixture','first'),('ses_other','/other','other');
        INSERT INTO message VALUES('msg_one','ses_one',1,'{\"role\":\"user\"}'),('msg_other','ses_other',2,'{\"role\":\"user\"}');
        INSERT INTO part VALUES('prt_one','msg_one','ses_one',1,'{\"type\":\"text\",\"text\":\"before\",\"unknown\":42}'),
            ('prt_other','msg_other','ses_other',2,'{\"type\":\"text\",\"text\":\"untouched\"}');").unwrap();
    let source = crate::history::opencode_db_session_path(&physical, "ses_one");
    register(&db, "opencode", "ses_one", &source);
    let document = read_local(&db, "opencode", "ses_one").unwrap();
    assert_eq!(document.path, physical.to_string_lossy());
    assert_eq!(document.name, "ses_one.json");
    let mut view: Value = serde_json::from_str(&document.text).unwrap();
    view["messages"][0]["parts"][0]["data"]["text"] = serde_json::json!("edited 汉🦀");
    write_local(&db, "opencode", "ses_one", &view.to_string()).unwrap();
    let selected: String = native
        .query_row("SELECT data FROM part WHERE id='prt_one'", [], |row| {
            row.get(0)
        })
        .unwrap();
    let selected: Value = serde_json::from_str(&selected).unwrap();
    assert_eq!(selected["text"], "edited 汉🦀");
    assert_eq!(selected["unknown"], 42);
    let unrelated: String = native
        .query_row("SELECT data FROM part WHERE id='prt_other'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(unrelated, "{\"type\":\"text\",\"text\":\"untouched\"}");
}

#[test]
fn native_identity_and_corrupt_json_are_rejected_without_writeback() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.path("sid-one.jsonl");
    let before = omp_text("sid-one", "before");
    std::fs::write(&path, &before).unwrap();
    register(&db, "omp", "sid-one", &path);
    for invalid in [
        omp_text("sid-two", "wrong id"),
        "{broken\n".into(),
        "{\"type\":\"message\"}\n".into(),
    ] {
        assert!(write_local(&db, "omp", "sid-one", &invalid).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }
    std::fs::write(&path, omp_text("sid-two", "stale source")).unwrap();
    assert!(read_local(&db, "omp", "sid-one").is_err());
}

#[test]
fn complete_document_cap_rejects_raw_and_decompressed_prefixes() {
    let scratch = Scratch::new();
    let raw = scratch.path("oversized.jsonl");
    std::fs::File::create(&raw)
        .unwrap()
        .set_len(MAX_SESSION_DOCUMENT_BYTES + 1)
        .unwrap();
    assert!(read_native_text("claude", &raw)
        .unwrap_err()
        .contains("64 MiB"));
    let compressed = scratch.path("session.jsonl.zstd");
    let mut encoder =
        zstd::stream::write::Encoder::new(std::fs::File::create(&compressed).unwrap(), 3).unwrap();
    let block = [b'a'; 64 * 1024];
    for _ in 0..1025 {
        encoder.write_all(&block).unwrap();
    }
    encoder.finish().unwrap();
    assert!(read_native_text("dsh", &compressed)
        .unwrap_err()
        .contains("64 MiB"));
    assert!(bounded_utf8(vec![0xff]).is_err());
}

#[test]
fn virtual_opencode_path_must_match_requested_session() {
    let scratch = Scratch::new();
    let path = crate::history::opencode_db_session_path(&scratch.path("opencode.db"), "ses_other");
    assert!(physical_source("opencode", "ses_one", &path).is_err());
    assert_eq!(
        physical_source("opencode", "ses_other", &path).unwrap(),
        scratch.path("opencode.db")
    );
}

#[test]
fn atomic_write_preserves_readonly_and_missing_sources() {
    let scratch = Scratch::new();
    let path = scratch.path("native.jsonl");
    assert!(atomic_write_existing(&path, b"new").is_err());
    assert!(!path.exists());
    std::fs::write(&path, b"before").unwrap();
    let original_permissions = std::fs::metadata(&path).unwrap().permissions();
    let mut readonly = original_permissions.clone();
    readonly.set_readonly(true);
    std::fs::set_permissions(&path, readonly).unwrap();
    assert!(atomic_write_existing(&path, b"after").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"before");
    std::fs::set_permissions(&path, original_permissions).unwrap();
}

#[cfg(unix)]
#[test]
fn atomic_write_preserves_private_permissions_and_rejects_symlink() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let scratch = Scratch::new();
    let source = scratch.path("private.jsonl");
    std::fs::write(&source, b"before").unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o600)).unwrap();
    atomic_write_existing(&source, b"after").unwrap();
    assert_eq!(
        std::fs::metadata(&source).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let alias = scratch.path("alias.jsonl");
    symlink(&source, &alias).unwrap();
    assert!(atomic_write_existing(&alias, b"escape").is_err());
    assert_eq!(std::fs::read(&source).unwrap(), b"after");
}

#[cfg(target_os = "linux")]
#[test]
fn atomic_write_preserves_named_user_denial_not_only_acl_mask() {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new();
    let path = scratch.path("acl.jsonl");
    std::fs::write(&path, b"before").unwrap();
    let file = File::open(&path).unwrap();
    // Linux POSIX ACL v2: owner rw; named user denied; group denied;
    // mask rw; other denied. chmod-only 0660 would grant group access.
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, permissions, id) in [
        (1u16, 6u16, u32::MAX),
        (2, 0, 12345),
        (4, 0, u32::MAX),
        (16, 6, u32::MAX),
        (32, 0, u32::MAX),
    ] {
        acl.extend_from_slice(&tag.to_le_bytes());
        acl.extend_from_slice(&permissions.to_le_bytes());
        acl.extend_from_slice(&id.to_le_bytes());
    }
    assert_eq!(
        unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                b"system.posix_acl_access\0".as_ptr().cast(),
                acl.as_ptr().cast(),
                acl.len(),
                0,
            )
        },
        0,
        "fixture filesystem must support access ACLs"
    );
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o660);
    let before = linux_access_acl(&file).unwrap().unwrap();
    atomic_write_existing(&path, b"after").unwrap();
    let saved = File::open(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"after");
    assert_eq!(
        linux_access_acl(&saved).unwrap(),
        Some(before),
        "named-user/group denial must survive the displayed group mask"
    );
    assert_eq!(
        saved.metadata().unwrap().permissions().mode() & 0o777,
        0o660
    );
}

#[cfg(windows)]
#[test]
fn windows_failed_replace_keeps_original_and_recovers_backup_without_overwrite() {
    use std::os::windows::fs::OpenOptionsExt;
    let scratch = Scratch::new();
    let path = scratch.path("native.jsonl");
    let staged = scratch.path("staged.jsonl");
    std::fs::write(&path, b"original").unwrap();
    std::fs::write(&staged, b"edited").unwrap();
    let held = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    assert!(replace_existing(&staged, &path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    drop(held);
    let backup = scratch.path("original.bak");
    let failure = recover_windows_replacement_failure(
        &path,
        &backup,
        std::io::Error::from_raw_os_error(1176),
    );
    assert!(failure.to_string().contains("1176"));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"original",
        "1176 with backup retains the original filename"
    );
    assert_eq!(std::fs::read(&staged).unwrap(), b"edited");
    assert!(!backup.exists());
    std::fs::rename(&path, &backup).unwrap();
    let failure = recover_windows_replacement_failure(
        &path,
        &backup,
        std::io::Error::from_raw_os_error(1177),
    );
    assert!(failure.to_string().contains("original source restored"));
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    std::fs::write(&backup, b"preserved original").unwrap();
    let failure = recover_windows_replacement_failure(
        &path,
        &backup,
        std::io::Error::from_raw_os_error(1177),
    );
    assert!(failure
        .to_string()
        .contains("destination was not overwritten"));
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    assert_eq!(std::fs::read(&backup).unwrap(), b"preserved original");
    let failure = recover_windows_replacement_failure(
        &path,
        &backup,
        std::io::Error::from_raw_os_error(1176),
    );
    assert!(failure
        .to_string()
        .contains("destination was not overwritten"));
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    assert_eq!(
        std::fs::read(&backup).unwrap(),
        b"preserved original",
        "unexpected backup must never be deleted on failure"
    );
    let absent = scratch.path("missing-parent/native.jsonl");
    let failure = recover_windows_replacement_failure(
        &absent,
        &backup,
        std::io::Error::from_raw_os_error(1177),
    );
    assert!(failure.to_string().contains("restoration failed"));
    assert!(failure
        .to_string()
        .contains(&backup.to_string_lossy().into_owned()));
    assert_eq!(std::fs::read(&backup).unwrap(), b"preserved original");
}

#[test]
fn remote_identity_transport_and_shell_boundaries() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = "/home/dev/.omp/agent/sessions/-fixture/2026_sid-one.jsonl";
    assert!(remote_transport(&db, Some("/unregistered"), "omp", "sid-one", path).is_err());
    assert!(remote_transport(&db, None, "omp", "sid-one", path).is_err());
    let meta = serde_json::json!({"wsl":{"host":"127.0.0.1","user":"fixture","distro":"Ubuntu","workspace":"/fixture"}});
    db.0.lock().execute("INSERT INTO workspaces(id,path,name,meta) VALUES('fixture','/registered','fixture',?1)", [meta.to_string()]).unwrap();
    let bound = remote_transport(&db, Some("/registered"), "omp", "sid-one", path).unwrap();
    assert_eq!(bound.host, "127.0.0.1");
    assert_eq!(bound.workspace.as_deref(), Some("/fixture"));
    assert!(validate_remote_path("omp", "sid-one", "/etc/escape.jsonl").is_err());
    assert!(validate_remote_path(
        "omp",
        "sid-one",
        "/home/dev/.omp/agent/sessions/../escape.jsonl"
    )
    .is_err());
    assert!(
        remote_write_script("omp", "sid-one", path, &omp_text("sid-other", "x"), "old").is_err()
    );
    assert!(remote_write_script("omp", "sid-one", path, &omp_text("sid-one", "x"), "").is_err());
}

#[test]
fn opencode_v2_editor_reloads_saved_history_and_rejects_external_changes() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let file = scratch.path("opencode.db");
    let native = rusqlite::Connection::open(&file).unwrap();
    native.execute_batch(r#"PRAGMA journal_mode=WAL;
        CREATE TABLE session_v2(id TEXT PRIMARY KEY, title TEXT);
        CREATE TABLE session_message(id TEXT PRIMARY KEY,session_id TEXT,type TEXT,seq INTEGER,time_created INTEGER,data TEXT);
        INSERT INTO session_v2 VALUES('ses_one','original');
        INSERT INTO session_message VALUES('msg_one','ses_one','user',1,1,'{"text":"before"}');"#).unwrap();
    let source = crate::history::opencode_v2_db_session_path(&file, "ses_one");
    register(&db, "opencode", "ses_one", &source);
    let page = || {
        crate::history::reader::load_session_page_blocking(
            &db, "opencode", "ses_one", None, None, false,
        )
        .unwrap()
    };
    assert_eq!(page().messages[0].text, "before");
    let doc = read_local(&db, "opencode", "ses_one").unwrap();
    assert_eq!(doc.path, file.to_string_lossy());
    let saved = write_local_document(
        &db,
        "opencode",
        "ses_one",
        doc.text.replace("before", "保存成功"),
        &doc.version,
    )
    .unwrap();
    assert_eq!(page().messages[0].text, "保存成功");
    native
        .execute(
            "UPDATE session_message SET data=?1",
            [r#"{"text":"external"}"#],
        )
        .unwrap();
    let conflict = write_local_document(&db, "opencode", "ses_one", doc.text, &saved.version);
    assert_eq!(conflict.err().as_deref(), Some(SESSION_EDIT_CONFLICT));
    assert_eq!(page().messages[0].text, "external");
}
