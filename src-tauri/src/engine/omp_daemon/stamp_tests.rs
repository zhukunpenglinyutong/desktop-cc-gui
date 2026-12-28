use super::*;

#[test]
fn file_stamp_ignores_trailing_blank_lines_but_tracks_real_edits() {
    let dir = std::env::temp_dir().join(format!("ccgui-omp-stamp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("models.yml");
    std::fs::write(&path, "providers:\n  a: {}\n").unwrap();
    let baseline = file_stamp(&path).unwrap();

    // OMP's YAML writer appends blank lines on every registry rewrite.
    std::fs::write(&path, "providers:\n  a: {}\n\n\n\n").unwrap();
    assert_eq!(file_stamp(&path), Some(baseline));

    // A real user edit must still invalidate the fingerprint.
    std::fs::write(&path, "providers:\n  a: {}\n  b: {}\n").unwrap();
    assert_ne!(file_stamp(&path), Some(baseline));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_restore_model_extracts_the_selector_from_omp_errors() {
    assert_eq!(
        missing_restore_model(
            "rpc:-32603:Internal error: Could not restore model plugin_x/[aistudio]gemini-4-neon"
        ),
        Some("plugin_x/[aistudio]gemini-4-neon")
    );
    assert_eq!(
        missing_restore_model("Could not restore model a/b. Using c/d"),
        Some("a/b")
    );
    assert_eq!(
        missing_restore_model("rpc:-32603:Internal error: boom"),
        None
    );
}

#[test]
fn qualified_model_uses_the_session_channel_for_bare_ids() {
    assert_eq!(qualified_model(Some("p/m"), None).as_deref(), Some("p/m"));
    assert_eq!(
        qualified_model(Some("m"), Some("p")).as_deref(),
        Some("p/m")
    );
    assert_eq!(qualified_model(Some("m"), None), None);
    assert_eq!(qualified_model(None, Some("p")), None);
}

/// A deleted model must be replaced by a `model_change` chained onto the
/// transcript's last entry, so OMP's resume restores the new model and the
/// conversation tree stays linear.
#[test]
fn append_model_change_chains_onto_the_last_entry() {
    let dir = std::env::temp_dir().join(format!("ccgui-omp-mc-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("s.jsonl");
    std::fs::write(
            &path,
            "{\"type\":\"session\",\"id\":\"s1\"}\n{\"type\":\"message\",\"id\":\"abc\",\"parentId\":null}",
        )
        .unwrap();
    append_model_change(&path, "p/new-model").unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    let entry: Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(entry["type"], "model_change");
    assert_eq!(entry["parentId"], "abc");
    assert_eq!(entry["model"], "p/new-model");
    assert_eq!(entry["role"], "default");
    assert!(text.ends_with('\n'));
    let _ = std::fs::remove_dir_all(&dir);
}
