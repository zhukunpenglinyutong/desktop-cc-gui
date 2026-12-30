use super::*;

// The workspace/global split is exercised through the raw helpers with
// scratch dirs; prompt_roots' ensure_allowed check needs a live Db and
// is covered by the desktop smoke path instead.

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ccgui-prompts-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn scratch_roots(name: &str) -> (PathBuf, Vec<(PathBuf, &'static str)>) {
    let root = scratch_dir(name);
    let roots = vec![
        (workspace_prompts_dir(&root), "workspace"),
        (root.join("global"), "global"),
    ];
    for (dir, _) in &roots {
        fs::create_dir_all(dir).unwrap();
    }
    (root, roots)
}

#[test]
fn frontmatter_parsing() {
    let (description, hint, body) =
        parse_frontmatter("---\ndescription: \"计划流程\"\nargument-hint: [target]\n---\n正文\n");
    assert_eq!(description.as_deref(), Some("计划流程"));
    assert_eq!(hint.as_deref(), Some("[target]"));
    assert_eq!(body, "正文\n");

    // No fence → whole file is body.
    let (description, hint, body) = parse_frontmatter("plain body\n");
    assert_eq!(description, None);
    assert_eq!(hint, None);
    assert_eq!(body, "plain body\n");

    // Unterminated fence → treated as body, meta discarded.
    let (description, _, body) = parse_frontmatter("---\ndescription: x\nnever closed\n");
    assert_eq!(description, None);
    assert_eq!(body, "---\ndescription: x\nnever closed\n");
}

#[test]
fn prompt_name_validation() {
    assert!(sanitize_prompt_name("  ").is_err());
    assert!(sanitize_prompt_name("has space").is_err());
    assert!(sanitize_prompt_name("a/b").is_err());
    assert!(sanitize_prompt_name("a\\b").is_err());
    assert_eq!(sanitize_prompt_name(" plan ").unwrap(), "plan");
}

#[test]
fn create_list_update_delete_move_round_trip() {
    let (_root, roots) = scratch_roots("roundtrip");
    let workspace_dir = roots[0].0.clone();
    let global_dir = roots[1].0.clone();

    // create (through the same helpers the command uses)
    let name = sanitize_prompt_name("plan").unwrap();
    let target = workspace_dir.join(format!("{name}.md"));
    let body = build_prompt_contents(Some("计划"), Some("[t]"), "正文\n");
    fs::write(&target, body).unwrap();

    let entries = discover_prompts_in(&workspace_dir, "workspace");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "plan");
    assert_eq!(entries[0].description.as_deref(), Some("计划"));
    assert_eq!(entries[0].argument_hint.as_deref(), Some("[t]"));
    assert_eq!(entries[0].content, "正文\n");

    // update = rewrite with merged meta + rename
    let renamed = workspace_dir.join("plan-v2.md");
    let body = build_prompt_contents(None, None, "新正文\n");
    fs::write(&renamed, body).unwrap();
    fs::remove_file(&target).unwrap();
    let entry = read_prompt_entry(&renamed, "workspace").unwrap();
    assert_eq!(entry.name, "plan-v2");
    assert_eq!(entry.description, None);
    assert_eq!(entry.content, "新正文\n");

    // move to global
    let dest = global_dir.join("plan-v2.md");
    move_file(&renamed, &dest).unwrap();
    assert!(!renamed.exists());
    let entry = read_prompt_entry(&dest, "global").unwrap();
    assert_eq!(entry.scope, "global");
    assert_eq!(entry.content, "新正文\n");

    // delete
    fs::remove_file(&dest).unwrap();
    assert!(discover_prompts_in(&global_dir, "global").is_empty());
}

#[test]
fn rejects_paths_outside_prompt_roots() {
    let (root, roots) = scratch_roots("escape");
    let outside = root.join("outside.md");
    fs::write(&outside, "not a prompt").unwrap();
    assert!(ensure_within_roots(&outside, &roots).is_err());

    // `..` escaping the prompts dir is rejected after canonicalization.
    let escape = roots[0].0.join("..").join("outside.md");
    assert!(ensure_within_roots(&escape, &roots).is_err());

    // A real prompt inside the workspace dir passes.
    let inside = roots[0].0.join("ok.md");
    fs::write(&inside, "body").unwrap();
    assert!(ensure_within_roots(&inside, &roots).is_ok());
}

#[test]
fn legacy_import_copies_global_workspace_and_custom_home_prompts() {
    let root = scratch_dir("legacy-import");
    let db = crate::db::Db::open_at(&root.join("app.db")).unwrap();

    // Legacy tree: default codex-home prompts, one workspace's prompts
    // under the old app-data dir, and a custom codex home for that
    // workspace.
    let legacy_global = root.join("legacy-global/prompts");
    let legacy_app_data = root.join("legacy-app-data");
    let project = root.join("project");
    let custom_home = root.join("custom-home");
    fs::create_dir_all(&legacy_global).unwrap();
    fs::create_dir_all(legacy_app_data.join("workspaces/w1/prompts")).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(custom_home.join("prompts")).unwrap();
    fs::write(legacy_global.join("g.md"), "global body").unwrap();
    fs::write(legacy_global.join("notes.txt"), "not a prompt").unwrap();
    fs::write(
        legacy_app_data.join("workspaces/w1/prompts/w.md"),
        "workspace body",
    )
    .unwrap();
    fs::write(custom_home.join("prompts/c.md"), "custom home body").unwrap();

    let workspaces_json = root.join("workspaces.json");
    // Serialize, never interpolate: a Windows path lands backslashes inside
    // the JSON string literal ("C:\Users\…" → invalid escape) and the
    // fixture fails to parse before the import under test even runs.
    fs::write(
        &workspaces_json,
        serde_json::to_vec(&serde_json::json!([
            {
                "id": "w1",
                "path": project,
                "settings": {"codexHome": custom_home},
            },
            {"id": "gone", "path": root.join("missing")},
        ]))
        .unwrap(),
    )
    .unwrap();

    let dest_global = root.join("new-global");
    import_legacy_prompts_from(
        &db,
        &workspaces_json,
        &legacy_app_data,
        &legacy_global,
        &dest_global,
    )
    .unwrap();

    assert_eq!(
        fs::read_to_string(dest_global.join("g.md")).unwrap(),
        "global body"
    );
    assert!(
        !dest_global.join("notes.txt").exists(),
        "only *.md files are imported"
    );
    assert_eq!(
        fs::read_to_string(project.join(".ccgui/prompts/w.md")).unwrap(),
        "workspace body"
    );
    assert_eq!(
        fs::read_to_string(project.join(".ccgui/prompts/c.md")).unwrap(),
        "custom home body",
        "a custom codex home's prompts land in the workspace scope"
    );
    assert!(
        legacy_global.join("g.md").exists(),
        "copy, never move: the Codex CLI still reads the legacy dir"
    );
    assert!(
        !root.join("missing/.ccgui").exists(),
        "workspaces whose path is gone are skipped"
    );
}

#[test]
fn legacy_prompt_import_runs_once_and_never_overwrites() {
    let root = scratch_dir("legacy-import-once");
    let db = crate::db::Db::open_at(&root.join("app.db")).unwrap();
    let legacy_global = root.join("legacy-global/prompts");
    fs::create_dir_all(&legacy_global).unwrap();
    fs::write(legacy_global.join("g.md"), "legacy").unwrap();
    let dest_global = root.join("new-global");
    fs::create_dir_all(&dest_global).unwrap();
    fs::write(dest_global.join("g.md"), "mine").unwrap();
    let workspaces_json = root.join("workspaces.json");
    fs::write(&workspaces_json, "[]").unwrap();

    import_legacy_prompts_from(
        &db,
        &workspaces_json,
        &root.join("app-data"),
        &legacy_global,
        &dest_global,
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(dest_global.join("g.md")).unwrap(),
        "mine",
        "a name conflict keeps the new app's file"
    );

    fs::write(legacy_global.join("late.md"), "late").unwrap();
    import_legacy_prompts_from(
        &db,
        &workspaces_json,
        &root.join("app-data"),
        &legacy_global,
        &dest_global,
    )
    .unwrap();
    assert!(
        !dest_global.join("late.md").exists(),
        "the flagged import never re-runs"
    );
}

#[test]
fn legacy_custom_codex_home_resolution_rules() {
    let global = PathBuf::from("/def/prompts");

    // Resolving to the default home → None (the global copy covers it).
    let entry = serde_json::json!({"id": "w", "path": "/repo", "settings": {"codexHome": "/def"}});
    let by_id = std::collections::HashMap::new();
    assert_eq!(legacy_custom_codex_home(&entry, &by_id, &global), None);

    // Relative values resolve against the owning workspace's path.
    let entry =
        serde_json::json!({"id": "w", "path": "/repo", "settings": {"codexHome": ".codex"}});
    assert_eq!(
        legacy_custom_codex_home(&entry, &by_id, &global),
        Some(PathBuf::from("/repo/.codex"))
    );

    // A worktree child inherits the parent's override, resolved against
    // the parent's path.
    let parent = serde_json::json!({"id": "p", "path": "/parent", "settings": {"codexHome": "ph"}});
    let child = serde_json::json!({"id": "c", "path": "/child", "parentId": "p"});
    let by_id: std::collections::HashMap<&str, &serde_json::Value> =
        [("p", &parent), ("c", &child)].into_iter().collect();
    assert_eq!(
        legacy_custom_codex_home(&child, &by_id, &global),
        Some(PathBuf::from("/parent/ph"))
    );

    // No override anywhere → None.
    let plain = serde_json::json!({"id": "x", "path": "/x"});
    assert_eq!(legacy_custom_codex_home(&plain, &by_id, &global), None);
}
