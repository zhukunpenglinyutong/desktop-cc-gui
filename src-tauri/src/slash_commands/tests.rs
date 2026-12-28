use super::*;

fn mk_entry(name: &str, kind: SlashEntryKind) -> SlashCommandEntry {
    SlashCommandEntry {
        name: name.to_string(),
        description: None,
        argument_hint: None,
        source: "workspace".to_string(),
        kind,
    }
}
use std::fs;

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ccgui-slash-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn derives_namespaced_names_from_directories() {
    let root = scratch_dir("derive");
    let nested = root.join("aimax");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("plan.md"), "# Plan\n").unwrap();
    fs::write(root.join("commit.md"), "# Commit\n").unwrap();
    fs::write(root.join("README.md"), "docs, not a command").unwrap();
    fs::write(root.join("notes.txt"), "not markdown").unwrap();

    let entries = discover_commands_in(&root, &root, "workspace");
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["aimax:plan", "commit"]);
}

#[test]
fn frontmatter_overrides_name_and_carries_description() {
    let root = scratch_dir("frontmatter");
    fs::write(
        root.join("x.md"),
        "---\nname: custom:run\ndescription: \"运行流程\"\nargument-hint: [target]\n---\nbody\n",
    )
    .unwrap();
    let entries = discover_commands_in(&root, &root, "global");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "custom:run");
    assert_eq!(entries[0].description.as_deref(), Some("运行流程"));
    assert_eq!(entries[0].argument_hint.as_deref(), Some("[target]"));
}

#[test]
fn workspace_shadows_global_on_name_collision() {
    let merged = merge_entries_by_priority(vec![
        vec![SlashCommandEntry {
            name: "plan".into(),
            description: Some("workspace".into()),
            argument_hint: None,
            source: "workspace".into(),
            kind: SlashEntryKind::Command,
        }],
        vec![SlashCommandEntry {
            name: "Plan".into(),
            description: Some("global".into()),
            argument_hint: None,
            source: "global".into(),
            kind: SlashEntryKind::Command,
        }],
    ]);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].description.as_deref(), Some("workspace"));
}

#[test]
fn advertised_cli_commands_follow_the_disk_catalog_without_shadowing_disk_entries() {
    let merged = merge_catalog(
        vec![vec![
            mk_entry("commit", SlashEntryKind::Command),
            // A user-defined command wins over the engine's same-named one.
            mk_entry("loop", SlashEntryKind::Command),
        ]],
        vec![vec![mk_entry("code-review", SlashEntryKind::Skill)]],
        vec![
            "loop".into(),
            "commit".into(),
            "superpowers:brainstorming".into(),
            "/usage".into(),
            // Case-insensitive duplicate, a blank entry and a name with a
            // space are dropped.
            "LOOP".into(),
            "  ".into(),
            "bad name".into(),
        ],
    );
    let names: Vec<(&str, SlashEntryKind)> = merged
        .iter()
        .map(|entry| (entry.name.as_str(), entry.kind))
        .collect();
    assert_eq!(
        names,
        vec![
            ("commit", SlashEntryKind::Command),
            ("loop", SlashEntryKind::Command),
            ("code-review", SlashEntryKind::Skill),
            ("superpowers:brainstorming", SlashEntryKind::Cli),
            ("usage", SlashEntryKind::Cli),
        ]
    );
    assert!(merged
        .iter()
        .filter(|entry| entry.kind == SlashEntryKind::Cli)
        .all(|entry| entry.source == "cli" && entry.description.is_none()));
}

#[test]
fn disk_entries_stay_within_the_menu_cap_when_cli_advertises_many() {
    // 前端 `/` 菜单默认只渲染前 50 条（SLASH_MENU_LIMIT）
    let advertised: Vec<String> = (0..60).map(|i| format!("builtin-{i:02}")).collect();
    let merged = merge_catalog(
        vec![vec![mk_entry("commit", SlashEntryKind::Command)]],
        vec![vec![mk_entry("code-review", SlashEntryKind::Skill)]],
        advertised,
    );
    let first_50: Vec<&str> = merged.iter().take(50).map(|e| e.name.as_str()).collect();
    assert!(first_50.contains(&"commit"), "用户命令被挤出前 50 条");
    assert!(first_50.contains(&"code-review"), "用户技能被挤出前 50 条");
}

#[test]
fn internal_cli_names_are_not_listed() {
    let merged = merge_catalog(
        vec![],
        vec![],
        vec!["__remote-workflow".into(), "loop".into(), "heapdump".into()],
    );
    let names: Vec<&str> = merged.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["loop"]);
}

#[test]
fn discovers_skills_from_skill_md_directories() {
    let root = scratch_dir("skills");
    let review = root.join("code-review");
    fs::create_dir_all(&review).unwrap();
    fs::write(
        review.join("SKILL.md"),
        "---\ndescription: \"审查代码\"\n---\nbody\n",
    )
    .unwrap();
    let named = root.join("renamed");
    fs::create_dir_all(&named).unwrap();
    fs::write(named.join("SKILL.md"), "---\nname: custom-skill\n---\n").unwrap();
    let no_manifest = root.join("no-manifest");
    fs::create_dir_all(&no_manifest).unwrap();
    fs::write(root.join("loose.md"), "not a skill dir").unwrap();

    let entries = discover_skills_in(&root, "workspace");
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["code-review", "custom-skill"]);
    assert!(entries.iter().all(|e| e.kind == SlashEntryKind::Skill));
    assert_eq!(entries[0].description.as_deref(), Some("审查代码"));
    assert!(entries.iter().all(|e| e.argument_hint.is_none()));
}

#[test]
fn bundled_creator_skill_is_discoverable_by_the_picker() {
    // 内置插件开发 skill：随应用分发（src-tauri/resources/skills，由
    // creator_skill.rs 装进各引擎的 skills 根）。这里用选择器自己的解析
    // 器读它——frontmatter 写坏等于 `/ccgui-plugin-creator` 从未存在，
    // 而那是用户可见功能，必须在仓库里就能拦住。
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join("skills");
    let entries = discover_skills_in(&root, "bundled");
    let entry = entries
        .iter()
        .find(|e| e.name == "ccgui-plugin-creator")
        .expect("bundled creator skill must be discoverable");
    assert!(
        entry.kind == SlashEntryKind::Skill,
        "bundled creator skill must be a skill entry"
    );
    let description = entry.description.as_deref().unwrap_or_default();
    assert!(
        description.contains("插件"),
        "description drives skill triggering; got {description:?}"
    );
}

#[test]
fn collects_plugin_skills_dirs_at_any_nesting() {
    let root = scratch_dir("plugin-cache");
    let cache = root.join("plugins").join("cache");
    // Two layouts seen in the wild: cache/<plugin>/<version>/skills and
    // cache/<marketplace>/<plugin>/<version>/skills.
    let flat = cache.join("gsd").join("1.2.0").join("skills");
    let nested = cache
        .join("market")
        .join("aimax")
        .join("0.3.1")
        .join("skills");
    fs::create_dir_all(&flat).unwrap();
    fs::create_dir_all(&nested).unwrap();
    // A `skills` file (not dir) and a version dir without skills are ignored.
    fs::write(cache.join("gsd").join("skills"), "not a dir").unwrap();
    fs::create_dir_all(cache.join("empty").join("9.9.9")).unwrap();

    let dirs = codex_plugin_skills_dirs(&root);
    let paths: Vec<&Path> = dirs.iter().map(|(p, _)| p.as_path()).collect();
    assert_eq!(paths, vec![flat.as_path(), nested.as_path()]);
    assert!(dirs.iter().all(|(_, source)| *source == "plugin"));
    assert!(codex_plugin_skills_dirs(&root.join("missing")).is_empty());
}

#[test]
fn parses_multiline_block_scalar_description() {
    let content = "---\nname: lint-fix\ndescription: >\n  Fixes lint errors in codebase.\n  Do not use for general review.\n---\nbody\n";
    let (name, description, hint) = parse_command_frontmatter(content);
    assert_eq!(name.as_deref(), Some("lint-fix"));
    assert_eq!(
        description.as_deref(),
        Some("Fixes lint errors in codebase. Do not use for general review.")
    );
    assert_eq!(hint, None);
}

#[test]
fn parses_literal_block_scalar_description() {
    let content =
        "---\nname: multi-step\ndescription: |\n  Step 1: analyze\n  Step 2: execute\n---\nbody\n";
    let (name, description, hint) = parse_command_frontmatter(content);
    assert_eq!(name.as_deref(), Some("multi-step"));
    assert_eq!(
        description.as_deref(),
        Some("Step 1: analyze\nStep 2: execute")
    );
    assert_eq!(hint, None);
}

#[test]
fn discovers_system_skills_via_recursion_without_duplicate_io() {
    let root = scratch_dir("codex-skills");
    let sys_skill = root.join(".system").join("analytics-template");
    fs::create_dir_all(&sys_skill).unwrap();
    fs::write(
        sys_skill.join("SKILL.md"),
        "---\ndescription: \"System analytics skill\"\n---\n",
    )
    .unwrap();

    let entries = discover_skills_in(&root, "global");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "analytics-template");
    assert_eq!(entries[0].source, "global");
}

#[test]
fn discovers_workspace_skills_across_candidate_subpaths() {
    let ws = scratch_dir("ws-skills");
    // 1. .agents/skills (Codex CLI / Open Agent standard)
    let agent_skill = ws.join(".agents").join("skills").join("agent-worker");
    fs::create_dir_all(&agent_skill).unwrap();
    fs::write(
        agent_skill.join("SKILL.md"),
        "---\ndescription: \"agent worker skill\"\n---\n",
    )
    .unwrap();

    // 2. .codex/skills with lowercase skill.md
    let codex_skill = ws.join(".codex").join("skills").join("codex-worker");
    fs::create_dir_all(&codex_skill).unwrap();
    fs::write(
        codex_skill.join("skill.md"),
        "---\ndescription: \"codex worker skill\"\n---\n",
    )
    .unwrap();

    // 3. .skills
    let hidden_skill = ws.join(".skills").join("hidden-worker");
    fs::create_dir_all(&hidden_skill).unwrap();
    fs::write(hidden_skill.join("SKILL.md"), "---\n---\n").unwrap();

    // 4. skills (project visible root)
    let visible_skill = ws.join("skills").join("visible-worker");
    fs::create_dir_all(&visible_skill).unwrap();
    fs::write(visible_skill.join("SKILL.md"), "---\n---\n").unwrap();

    let dirs = skills_dirs(&ws);
    let ws_dirs: Vec<&Path> = dirs
        .iter()
        .filter(|(_, s)| *s == "workspace")
        .map(|(p, _)| p.as_path())
        .collect();
    assert_eq!(ws_dirs.len(), 4);

    let mut discovered = Vec::new();
    for (dir, source) in &dirs {
        if *source == "workspace" {
            discovered.extend(discover_skills_in(dir, source));
        }
    }
    let names: Vec<&str> = discovered.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"agent-worker"));
    assert!(names.contains(&"codex-worker"));
    assert!(names.contains(&"hidden-worker"));
    assert!(names.contains(&"visible-worker"));
    assert!(discovered.iter().all(|e| e.source == "workspace"));
}

#[test]
fn discovers_nested_category_skills() {
    let root = scratch_dir("nested-skills");
    let nested = root.join("analytics").join("dashboard");
    fs::create_dir_all(&nested).unwrap();
    fs::write(
        nested.join("SKILL.md"),
        "---\ndescription: \"Analytics dashboard template\"\n---\n",
    )
    .unwrap();

    let entries = discover_skills_in(&root, "workspace");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "dashboard");
    assert_eq!(
        entries[0].description.as_deref(),
        Some("Analytics dashboard template")
    );
}

#[test]
fn discovers_workspace_commands_across_candidate_subpaths() {
    let ws = scratch_dir("ws-commands");
    let agents_cmd = ws.join(".agents").join("commands");
    let codex_cmd = ws.join(".codex").join("commands");
    fs::create_dir_all(&agents_cmd).unwrap();
    fs::create_dir_all(&codex_cmd).unwrap();
    fs::write(agents_cmd.join("agent-deploy.md"), "# Deploy\n").unwrap();
    fs::write(codex_cmd.join("codex-test.md"), "# Test\n").unwrap();

    let dirs = commands_dirs(&ws);
    let ws_dirs: Vec<&Path> = dirs
        .iter()
        .filter(|(_, s)| *s == "workspace")
        .map(|(p, _)| p.as_path())
        .collect();
    assert_eq!(ws_dirs.len(), 2);

    let mut discovered = Vec::new();
    for (dir, source) in &dirs {
        if *source == "workspace" {
            discovered.extend(discover_commands_in(dir, dir, source));
        }
    }
    let names: Vec<&str> = discovered.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"agent-deploy"));
    assert!(names.contains(&"codex-test"));
}
