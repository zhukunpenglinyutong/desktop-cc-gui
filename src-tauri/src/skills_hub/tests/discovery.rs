use super::*;

#[test]
fn sanitize_path_segment_boundaries() {
    assert_eq!(sanitize_path_segment("pdf"), Some("pdf".to_string()));
    assert_eq!(sanitize_path_segment("  pdf  "), Some("pdf".to_string()));
    assert_eq!(
        sanitize_path_segment(".hidden"),
        Some(".hidden".to_string())
    );
    assert_eq!(sanitize_path_segment(""), None);
    assert_eq!(sanitize_path_segment("."), None);
    assert_eq!(sanitize_path_segment(".."), None);
    assert_eq!(sanitize_path_segment("a/b"), None);
    assert_eq!(sanitize_path_segment("a\\b"), None);
    assert_eq!(sanitize_path_segment("a\0b"), None);
}

#[test]
fn sanitize_relative_path_boundaries() {
    assert_eq!(sanitize_relative_path("a/b").as_deref(), Some("a/b"));
    assert_eq!(sanitize_relative_path("a\\b").as_deref(), Some("a/b"));
    assert_eq!(sanitize_relative_path("a//b").as_deref(), Some("a/b"));
    assert_eq!(sanitize_relative_path("  a/b  ").as_deref(), Some("a/b"));
    assert_eq!(sanitize_relative_path("~").as_deref(), Some("~"));
    assert_eq!(sanitize_relative_path(""), None);
    assert_eq!(sanitize_relative_path("/a/b"), None);
    assert_eq!(sanitize_relative_path("a/../b"), None);
    assert_eq!(sanitize_relative_path("a/./b"), None);
    assert_eq!(sanitize_relative_path("a:b"), None);
    assert_eq!(sanitize_relative_path("C:/x"), None);
    assert_eq!(sanitize_relative_path("C:\\x"), None);
    assert_eq!(sanitize_relative_path("\\\\server\\share"), None);
    assert_eq!(sanitize_relative_path("\\tmp"), None);
    assert_eq!(sanitize_relative_path("a\0b"), None);
    assert_eq!(sanitize_relative_path("C:foo"), None);
}

#[test]
fn sanitize_local_skill_path_rejects_dot_segments() {
    assert_eq!(sanitize_local_skill_path("a/b").as_deref(), Some("a/b"));
    assert_eq!(sanitize_local_skill_path(".hidden/x"), None);
    assert_eq!(sanitize_local_skill_path("a/.hidden"), None);
    assert_eq!(sanitize_local_skill_path("a/bad:seg"), None);
}

#[test]
fn install_name_from_directory_semantics() {
    assert_eq!(install_name_from_directory("a/b").as_deref(), Some("b"));
    assert_eq!(
        install_name_from_directory("single").as_deref(),
        Some("single")
    );
    assert_eq!(install_name_from_directory(".."), None);
    assert_eq!(install_name_from_directory("/abs"), None);
}

#[test]
fn read_yaml_field_variants() {
    assert_eq!(read_yaml_field("name: pdf-tools\n", "name"), "pdf-tools");
    assert_eq!(
        read_yaml_field("name: \"quoted name\"\n", "name"),
        "quoted name"
    );
    assert_eq!(read_yaml_field("name: 'single'\n", "name"), "single");
    assert_eq!(read_yaml_field("other: 1\n", "name"), "");
    assert_eq!(read_yaml_field("names: nope\n", "name"), "");
    assert_eq!(read_yaml_field("  name: nested\n", "name"), "nested");
    let block = "description: |\n  line one\n  line two\nname: x\n";
    assert_eq!(read_yaml_field(block, "description"), "line one line two");
    let folded = "description: >-\n  first\n\n  second\ntail: 1\n";
    assert_eq!(read_yaml_field(folded, "description"), "first  second");
}

#[test]
fn read_skill_metadata_frontmatter_and_fallback() {
    let md = "---\nname: pdf\ndescription: Extracts text from PDFs\n---\nbody\n";
    let meta = read_skill_metadata(md, "fallback");
    assert_eq!(meta.name, "pdf");
    assert_eq!(meta.description, "Extracts text from PDFs");
    let no_fm = read_skill_metadata("just body", "fallback-name");
    assert_eq!(no_fm.name, "fallback-name");
    assert_eq!(no_fm.description, "");
    let empty = read_skill_metadata("", "");
    assert_eq!(empty.name, "Skill");
    let spaced = read_skill_metadata("description: a   b\n\tc\n", "x");
    assert_eq!(spaced.description, "a b");
}

#[test]
fn skill_md_path_detection() {
    assert!(is_skill_md_path("SKILL.md"));
    assert!(is_skill_md_path("dir/SKILL.md"));
    assert!(is_skill_md_path("dir/sub/skill.md"));
    assert!(is_skill_md_path("dir/SkIlL.Md"));
    assert!(!is_skill_md_path("dir/SKILL.md.bak"));
    assert!(!is_skill_md_path("xskill.md"));
    assert_eq!(strip_skill_md_suffix("SKILL.md"), "");
    assert_eq!(strip_skill_md_suffix("dir/SKILL.md"), "dir");
    assert_eq!(strip_skill_md_suffix("dir/sub/skill.md"), "dir/sub");
    assert_eq!(strip_skill_md_suffix("dir/other.md"), "dir/other.md");
}

#[test]
fn hash_directory_stable_and_sensitive() {
    let temp = TestDir::new("hash");
    let skill = temp.path().join("skill");
    fs::create_dir_all(skill.join("sub")).unwrap();
    fs::write(skill.join("SKILL.md"), b"hello").unwrap();
    fs::write(skill.join("sub").join("a.txt"), b"aaa").unwrap();
    fs::write(skill.join(".DS_Store"), b"junk").unwrap();
    let first = hash_directory(&skill);
    assert_eq!(first, hash_directory(&skill));
    fs::write(skill.join(".DS_Store"), b"other junk").unwrap();
    assert_eq!(first, hash_directory(&skill));
    fs::write(skill.join("sub").join("a.txt"), b"aab").unwrap();
    assert_ne!(first, hash_directory(&skill));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let before = hash_directory(&skill);
        fs::set_permissions(
            skill.join("sub").join("a.txt"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        assert_ne!(before, hash_directory(&skill));
    }
}

/// 移除同步到引擎的副本时，目录符号链接必须连链接本身一起删掉。
/// Windows 的 `remove_file` 对目录 symlink 报 Access denied，只会留下
/// “copy still present” 并让下一次 copy 顺着链接写进 SSOT。
#[test]
fn remove_path_deletes_directory_and_dangling_symlinks() {
    let temp = TestDir::new("remove-link");
    let source = temp.path().join("source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("SKILL.md"), b"body").unwrap();

    let link = temp.path().join("linked");
    if symlink_dir(&source, &link).is_ok() {
        remove_path(&link);
        assert!(!is_symlink(&link), "link still present: {link:?}");
        assert!(source.join("SKILL.md").is_file(), "target was deleted");
    }

    let dangling = temp.path().join("dangling");
    if symlink_dir(&temp.path().join("missing"), &dangling).is_ok() {
        remove_path(&dangling);
        assert!(!is_symlink(&dangling), "dangling link still present");
    }
}

#[test]
fn source_signature_from_tree_semantics() {
    let tree = json!([
        {"type": "blob", "path": "skill/a.txt", "sha": "aaa"},
        {"type": "blob", "path": "skill/sub/b.txt", "sha": "bbb"},
        {"type": "blob", "path": "other/c.txt", "sha": "ccc"},
        {"type": "tree", "path": "skill/sub", "sha": "ddd"},
        {"type": "blob", "path": "skill/nosha"},
    ]);
    let tree = tree.as_array().unwrap();
    let signature = source_signature_from_tree(tree, "skill").unwrap();
    let mut hasher = Sha256::new();
    hasher.update("skill/a.txt:aaa\nskill/sub/b.txt:bbb");
    assert_eq!(signature, format!("{:x}", hasher.finalize()));
    assert!(source_signature_from_tree(tree, "missing").is_none());
    assert!(source_signature_from_tree(&[], "skill").is_none());
    assert!(source_signature_from_tree(tree, "").is_none());
}

#[test]
fn target_skill_path_guards() {
    let temp = TestDir::new("tsp");
    let root = temp.path().join("skills");
    assert_eq!(
        target_skill_path(&root, "a/b"),
        Some(resolve_lexical(&root.join("a").join("b")))
    );
    fs::create_dir_all(&root).unwrap();
    assert_eq!(target_skill_path(&root, "../x"), None);
    assert_eq!(target_skill_path(&root, "/etc/x"), None);
    let outside = temp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    symlink_dir(&outside, &root.join("link")).unwrap();
    assert_eq!(target_skill_path(&root, "link/x"), None);
    fs::create_dir_all(root.join("group")).unwrap();
    assert!(target_skill_path(&root, "group/x").is_some());
    let file_root = temp.path().join("file-root");
    fs::write(&file_root, b"x").unwrap();
    assert_eq!(target_skill_path(&file_root, "a"), None);
}

#[test]
fn assert_not_nested_semantics() {
    let base = Path::new("/tmp/ccgui-nest-check");
    assert!(assert_not_nested(base, base).is_ok());
    assert!(assert_not_nested(base, &base.join("child")).is_err());
    assert!(assert_not_nested(&base.join("child"), base).is_err());
    assert!(assert_not_nested(&base.join("a"), &base.join("b")).is_ok());
}

/// skills.sh 的 id 与仓库目录名对齐：同名 / 去掉仓库前缀 / `:` 换 `-`；
/// 对不上返回 None（宁可报 not_found，也不拿别的技能正文冒充）。
#[test]
fn resolve_skill_dir_in_tree_matches_skills_sh_ids() {
    let tree = vec![
        json!({"type": "blob", "path": "skills/web-design-guidelines/SKILL.md"}),
        json!({"type": "blob", "path": "skills/react-best-practices/SKILL.md"}),
        json!({"type": "blob", "path": "deep/nested/react-best-practices/SKILL.md"}),
        json!({"type": "blob", "path": "plugins/stitch-build/skills/react-components/SKILL.md"}),
        json!({"type": "blob", "path": "skills/react-best-practices/references/notes.md"}),
        json!({"type": "tree", "path": "skills/react-best-practices"}),
        json!({"type": "blob", "path": "README.md"}),
    ];
    let dir_for = |id: &str| resolve_skill_dir_in_tree(&tree, id).unwrap_or_default();

    assert_eq!(
        dir_for("web-design-guidelines"),
        "skills/web-design-guidelines"
    );
    // 同名目录多处时取最浅的那个。
    assert_eq!(
        dir_for("react-best-practices"),
        "skills/react-best-practices"
    );
    // skills.sh 的 id 带仓库前缀（vercel-labs/agent-skills 的实际情况）。
    assert_eq!(
        dir_for("vercel-react-best-practices"),
        "skills/react-best-practices"
    );
    // `react:components` 在仓库里是 `react-components`。
    assert_eq!(
        dir_for("react:components"),
        "plugins/stitch-build/skills/react-components"
    );
    assert_eq!(dir_for("no-such-skill"), "");
    // 根目录 SKILL.md 不是目录对齐的责任。
    assert_eq!(dir_for("skills"), "");

    // 安装路径：给定目录可用时原样返回，不可用时回落到对齐结果。
    assert_eq!(
        resolve_existing_skill_dir(&tree, "skills/react-best-practices").unwrap_or_default(),
        "skills/react-best-practices"
    );
    assert_eq!(
        resolve_existing_skill_dir(&tree, "vercel-react-best-practices").unwrap_or_default(),
        "skills/react-best-practices"
    );
    assert_eq!(resolve_existing_skill_dir(&tree, "nope"), None);
    assert!(dir_has_skill_md(&tree, "skills/web-design-guidelines"));
    // 目录集合按前缀取（上游同款）：目录下没有 SKILL.md 就不算可安装目录。
    assert!(!dir_has_skill_md(
        &tree,
        "skills/react-best-practices/references"
    ));
}

/// 联网冒烟（默认 ignore，手动跑）：
/// `cargo test --lib remote_skill_content_live -- --ignored --nocapture`
/// 覆盖 skills.sh 的真实形态：id 带仓库前缀（`vercel-react-best-practices`）
/// 也要能解析到 `skills/react-best-practices/SKILL.md` 并读回 frontmatter。
#[ignore = "network: hits api.github.com and raw.githubusercontent.com"]
#[tokio::test]
async fn remote_skill_content_live_reads_the_repo_file() {
    let payload = remote_skill_content(
        "vercel-labs",
        "agent-skills",
        "main",
        "vercel-react-best-practices",
    )
    .await
    .expect("remote content");
    assert_eq!(
        js_string(payload.get("path")),
        "skills/react-best-practices/SKILL.md"
    );
    assert!(
        payload
            .get("markdown")
            .and_then(Value::as_str)
            .map(|text| text.contains("name:"))
            .unwrap_or(false),
        "{payload:?}"
    );
    assert!(
        !js_string(payload.get("description")).is_empty(),
        "{payload:?}"
    );

    // 仓库里确实没有的技能要报 not_found，而不是随便挑一个 SKILL.md。
    let missing = remote_skill_content("github", "awesome-copilot", "main", "gh-cli").await;
    match missing.expect_err("must be not_found") {
        SkillError::Coded(code, _) => assert_eq!(code, "not_found"),
        other => panic!("unexpected error: {other:?}"),
    }
}
