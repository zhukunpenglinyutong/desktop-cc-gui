use super::super::{grant_root_in, tests::Scratch};
use super::*;

#[test]
fn list_dir_flags_git_ignored_entries_and_omits_false() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    let workspace = Scratch::new();
    git2::Repository::init(&workspace.0).unwrap();
    std::fs::write(workspace.0.join(".gitignore"), "*.log\n").unwrap();
    std::fs::write(workspace.0.join("debug.log"), "").unwrap();
    std::fs::write(workspace.0.join("main.rs"), "").unwrap();
    let path = workspace.0.to_string_lossy().to_string();
    grant_root_in(&db, &path).unwrap();

    // Callers that only need names skip the Git work entirely.
    let plain = list_dir_blocking(&db, &path, None).unwrap();
    assert!(plain.iter().all(|e| !e.ignored));

    let entries = list_dir_blocking(&db, &path, Some(&path)).unwrap();
    let flag = |name: &str| entries.iter().find(|e| e.name == name).unwrap().ignored;
    assert!(flag(".git"));
    assert!(flag("debug.log"));
    assert!(!flag("main.rs"));
    assert!(!flag(".gitignore"));
    // Dirs still sort first; the flag does not reorder the listing.
    assert_eq!(entries[0].name, ".git");

    let json = serde_json::to_value(&entries).unwrap();
    let by_name = |name: &str| {
        json.as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(by_name("debug.log")["ignored"], true);
    assert!(by_name("main.rs").get("ignored").is_none());
}

#[test]
fn index_sees_gitignored_build_output_only_when_asked() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    std::fs::write(scratch.0.join(".gitignore"), b"release/\n").unwrap();
    std::fs::create_dir_all(scratch.0.join("release")).unwrap();
    std::fs::write(scratch.0.join("release").join("app.exe"), b"x").unwrap();
    let root = scratch.0.to_string_lossy().to_string();
    db.add_granted_root(&root).unwrap();

    let filtered = list_file_index_blocking(&db, &root, false).unwrap();
    assert!(!filtered.iter().any(|e| e.rel == "release/app.exe"));
    let all = list_file_index_blocking(&db, &root, true).unwrap();
    assert!(all.iter().any(|e| e.rel == "release/app.exe"));
}

#[test]
fn search_preserves_unicode_line_numbers_and_stops_at_invalid_utf8() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    let workspace = Scratch::new();
    let path = workspace.0.to_string_lossy();
    grant_root_in(&db, &path).unwrap();
    let text = format!("header\r\n  Ä中文{} \r\n", "😄".repeat(220));
    let mut bytes = text.into_bytes();
    bytes.extend_from_slice(b"\xff\n");
    bytes.extend_from_slice("ä中文\n".as_bytes());
    std::fs::write(workspace.0.join("notes.txt"), bytes).unwrap();

    let hits = search_text_blocking(&db, &path, " ä中文 ").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].line, 2);
    assert_eq!(hits[0].text, format!("Ä中文{}", "😄".repeat(197)));
    assert!(hits[0].path.ends_with("notes.txt"));
}

#[test]
fn search_caps_matches_across_files_and_ignores_blank_queries() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    let workspace = Scratch::new();
    let path = workspace.0.to_string_lossy();
    grant_root_in(&db, &path).unwrap();
    for file in ["one.txt", "two.txt"] {
        std::fs::write(workspace.0.join(file), "OK\n".repeat(125)).unwrap();
    }

    assert!(search_text_blocking(&db, &path, "  ").unwrap().is_empty());
    let hits = search_text_blocking(&db, &path, "ok").unwrap();
    assert_eq!(hits.len(), 200);
    assert_eq!(hits[125].line, 1);
    assert_ne!(hits[0].path, hits[125].path);
}
