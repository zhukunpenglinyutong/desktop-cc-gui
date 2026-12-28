use super::*;
use base64::Engine as _;

#[cfg(target_os = "linux")]
#[test]
fn remote_stale_and_unsafe_backup_saves_leave_native_bytes_untouched() {
    use std::os::unix::fs::symlink;
    let scratch = Scratch::new();
    let dir = scratch.path(".omp/agent/sessions/fixture");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sid-one.jsonl");
    let before = omp_text("sid-one", "before");
    std::fs::write(&path, &before).unwrap();
    let stat = std::process::Command::new("stat")
        .args(["-c", "%d:%i:%s:%y:%z", "--"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(stat.status.success());
    let signature = String::from_utf8(stat.stdout).unwrap();
    let script = remote_write_script(
        "omp",
        "sid-one",
        path.to_str().unwrap(),
        &omp_text("sid-one", "edited"),
        signature.trim(),
    )
    .unwrap();
    let backup = dir.join("sid-one.jsonl.ccgui-backup");
    let unrelated = dir.join("unrelated");
    std::fs::write(&unrelated, b"private backup").unwrap();
    symlink(&unrelated, &backup).unwrap();
    let result = std::process::Command::new("bash")
        .args(["-c", &script])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"private backup");
    std::fs::remove_file(&backup).unwrap();
    std::fs::write(&backup, b"previous backup").unwrap();
    let appended = format!("{before}{{\"type\":\"message\"}}\n");
    std::fs::write(&path, &appended).unwrap();
    let result = std::process::Command::new("bash")
        .args(["-c", &script])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains(SESSION_EDIT_CONFLICT));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), appended);
    assert_eq!(std::fs::read(&backup).unwrap(), b"previous backup");
}

#[cfg(target_os = "linux")]
#[test]
fn remote_script_writes_raw_and_compressed_actual_native_source() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new();
    let dir = scratch.path(".omp/agent/sessions/a'b");
    std::fs::create_dir_all(&dir).unwrap();
    for engine in ["omp", "dsh"] {
        let path = dir.join(if engine == "dsh" {
            "session.v3.jsonl.zstd"
        } else {
            "timestamp_sid-one.jsonl"
        });
        let before = omp_text("sid-one", "before");
        let after = omp_text("sid-one", "edited 汉🦀 $(touch /tmp/ccgui-injected) ' ");
        let bytes = if engine == "dsh" {
            zstd::stream::encode_all(before.as_bytes(), 3).unwrap()
        } else {
            before.into_bytes()
        };
        std::fs::write(&path, &bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let stat = std::process::Command::new("stat")
            .args(["-c", "%d:%i:%s:%y:%z", "--"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(stat.status.success());
        let signature = String::from_utf8(stat.stdout).unwrap();
        let script = remote_write_script(
            engine,
            "sid-one",
            path.to_str().unwrap(),
            &after,
            signature.trim(),
        )
        .unwrap();
        let result = std::process::Command::new("bash")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let backup = path.with_file_name(format!(
            "{}.ccgui-backup",
            path.file_name().unwrap().to_str().unwrap()
        ));
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
        let raw = String::from_utf8(result.stdout).unwrap();
        let document =
            parse_remote_source(engine, "sid-one", path.to_str().unwrap(), &raw).unwrap();
        assert_eq!(document.text, after);
        assert_ne!(document.version, signature.trim());
        let next = remote_write_script(
            engine,
            "sid-one",
            path.to_str().unwrap(),
            &document.text,
            &document.version,
        )
        .unwrap();
        let result = std::process::Command::new("bash")
            .args(["-c", &next])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let raw = String::from_utf8(result.stdout).unwrap();
        let document =
            parse_remote_source(engine, "sid-one", path.to_str().unwrap(), &raw).unwrap();
        assert_eq!(document.text, after);
        assert_eq!(read_native_text(engine, &path).unwrap(), after);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let stale = std::process::Command::new("bash")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(
            !stale.status.success(),
            "a stale remote source signature must reject another write"
        );
        assert!(String::from_utf8_lossy(&stale.stderr).contains(SESSION_EDIT_CONFLICT));
        std::fs::remove_file(&path).unwrap();
        let missing = std::process::Command::new("bash")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(!missing.status.success());
        assert!(!path.exists());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn remote_post_commit_append_is_returned_and_preserved_by_the_next_save() {
    let scratch = Scratch::new();
    let dir = scratch.path(".omp/agent/sessions/fixture");
    std::fs::create_dir_all(&dir).unwrap();
    let append = format!(
        "{}\n",
        serde_json::json!({"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"late CLI turn 汉🦀"}]}})
    );
    for engine in ["omp", "dsh"] {
        let path = dir.join(if engine == "dsh" {
            "session.v3.jsonl.zstd"
        } else {
            "sid-one.jsonl"
        });
        let before = omp_text("sid-one", "before");
        let submitted = omp_text("sid-one", "first GUI edit");
        let original_bytes = if engine == "dsh" {
            zstd::stream::encode_all(before.as_bytes(), 3).unwrap()
        } else {
            before.into_bytes()
        };
        let append_bytes = if engine == "dsh" {
            zstd::stream::encode_all(append.as_bytes(), 3).unwrap()
        } else {
            append.as_bytes().to_vec()
        };
        std::fs::write(&path, &original_bytes).unwrap();
        let stat = std::process::Command::new("stat")
            .args(["-c", "%d:%i:%s:%y:%z", "--"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(stat.status.success());
        let signature = String::from_utf8(stat.stdout).unwrap();
        let script = remote_write_script(
            engine,
            "sid-one",
            path.to_str().unwrap(),
            &submitted,
            signature.trim(),
        )
        .unwrap();
        // The external CLI appends immediately after the native rename,
        // before any post-commit stat/read. No sleeps or script rewrites.
        let external_append = r#"mv() {
            command mv "$@" || return
            if [ "${!#}" = "$CCGUI_APPEND_PATH" ]; then
                printf '%s' "$CCGUI_APPEND_BYTES" | base64 -d >> "$CCGUI_APPEND_PATH"
            fi
        }
        "#;
        let result = std::process::Command::new("bash")
            .args(["-c", &format!("{external_append}{script}")])
            .env("CCGUI_APPEND_PATH", &path)
            .env(
                "CCGUI_APPEND_BYTES",
                base64::engine::general_purpose::STANDARD.encode(&append_bytes),
            )
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let raw = String::from_utf8(result.stdout).unwrap();
        let document =
            parse_remote_source(engine, "sid-one", path.to_str().unwrap(), &raw).unwrap();
        assert_eq!(document.text, format!("{submitted}{append}"));
        assert_eq!(read_native_text(engine, &path).unwrap(), document.text);
        let stat = std::process::Command::new("stat")
            .args(["-c", "%d:%i:%s:%y:%z", "--"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(stat.status.success());
        assert_eq!(
            document.version,
            String::from_utf8(stat.stdout).unwrap().trim()
        );
        let committed_bytes = std::fs::read(&path).unwrap();
        let next_text = document.text.replace("first GUI edit", "second GUI edit");
        let next = remote_write_script(
            engine,
            "sid-one",
            path.to_str().unwrap(),
            &next_text,
            &document.version,
        )
        .unwrap();
        let result = std::process::Command::new("bash")
            .args(["-c", &next])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let raw = String::from_utf8(result.stdout).unwrap();
        let document =
            parse_remote_source(engine, "sid-one", path.to_str().unwrap(), &raw).unwrap();
        assert_eq!(document.text, next_text);
        assert!(document.text.contains("late CLI turn 汉🦀"));
        assert_eq!(read_native_text(engine, &path).unwrap(), next_text);
        let backup = path.with_file_name(format!(
            "{}.ccgui-backup",
            path.file_name().unwrap().to_str().unwrap()
        ));
        assert_eq!(std::fs::read(&backup).unwrap(), committed_bytes);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn remote_append_during_post_commit_snapshot_rejects_for_reload() {
    let scratch = Scratch::new();
    let dir = scratch.path(".omp/agent/sessions/fixture");
    std::fs::create_dir_all(&dir).unwrap();
    let append = format!(
        "{}\n",
        serde_json::json!({"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"late CLI turn"}]}})
    );
    for engine in ["omp", "dsh"] {
        let path = dir.join(if engine == "dsh" {
            "session.v3.jsonl.zstd"
        } else {
            "sid-one.jsonl"
        });
        let before = omp_text("sid-one", "before");
        let submitted = omp_text("sid-one", "GUI edit");
        let bytes = if engine == "dsh" {
            zstd::stream::encode_all(before.as_bytes(), 3).unwrap()
        } else {
            before.into_bytes()
        };
        let append_bytes = if engine == "dsh" {
            zstd::stream::encode_all(append.as_bytes(), 3).unwrap()
        } else {
            append.as_bytes().to_vec()
        };
        std::fs::write(&path, &bytes).unwrap();
        let stat = std::process::Command::new("stat")
            .args(["-c", "%d:%i:%s:%y:%z", "--"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(stat.status.success());
        let signature = String::from_utf8(stat.stdout).unwrap();
        let script = remote_write_script(
            engine,
            "sid-one",
            path.to_str().unwrap(),
            &submitted,
            signature.trim(),
        )
        .unwrap();
        // Append after dd emitted its snapshot bytes, before the final
        // metadata check. A successful status must never authorize them.
        let external_append = r#"dd() {
            command dd "$@" || return
            printf '%s' "$CCGUI_APPEND_BYTES" | base64 -d >> "$CCGUI_APPEND_PATH"
        }
        "#;
        let result = std::process::Command::new("bash")
            .args(["-c", &format!("{external_append}{script}")])
            .env("CCGUI_APPEND_PATH", &path)
            .env(
                "CCGUI_APPEND_BYTES",
                base64::engine::general_purpose::STANDARD.encode(&append_bytes),
            )
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(5),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stderr).contains(SESSION_EDIT_CONFLICT));
        assert_eq!(
            read_native_text(engine, &path).unwrap(),
            format!("{submitted}{append}")
        );
        let backup = path.with_file_name(format!(
            "{}.ccgui-backup",
            path.file_name().unwrap().to_str().unwrap()
        ));
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
    }
}
