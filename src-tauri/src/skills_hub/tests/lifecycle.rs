use super::*;

#[test]
fn registry_roundtrip_and_defaults() {
    let temp = TestDir::new("registry");
    let store = TestDir::new("registry-store");
    let _env = EnvGuard::new(&[("CCGUI_SKILLS_HUB_HOME", store.path())]);
    let registry = Registry {
        repos: default_repos(),
        skills: vec![json!({"id": "o/n:dir", "directory": "dir", "targets": ["claude"]})],
    };
    save_registry(&registry).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(registry_path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let loaded = read_registry();
    assert_eq!(loaded.repos.len(), 4);
    assert_eq!(loaded.skills.len(), 1);
    assert_eq!(
        loaded.skills[0].get("id").and_then(Value::as_str),
        Some("o/n:dir")
    );
    fs::write(registry_path(), b"not json").unwrap();
    let loaded = read_registry();
    assert!(loaded.skills.is_empty());
    assert_eq!(loaded.repos.len(), 4);
    fs::write(registry_path(), br#"{"repos":123,"skills":{}}"#).unwrap();
    let loaded = read_registry();
    assert_eq!(loaded.repos.len(), 4);
    assert_eq!(
        loaded.repos[0].get("owner").and_then(Value::as_str),
        Some("anthropics")
    );
    assert!(loaded.skills.is_empty());
    let _ = fs::remove_file(registry_path());
    let loaded = read_registry();
    assert_eq!(loaded.repos.len(), 4);
    assert!(loaded.skills.is_empty());
    let _ = &temp;
}

#[test]
fn purge_expired_trash_ttl() {
    let store = TestDir::new("trash");
    let _env = EnvGuard::new(&[("CCGUI_SKILLS_HUB_HOME", store.path())]);
    let old_stamp = now_ms() - (TRASH_TTL_MS + 60_000);
    let new_stamp = now_ms();
    let old_trash = trash_dir().join("b2xk-1");
    fs::create_dir_all(&old_trash).unwrap();
    let registry = Registry {
        repos: default_repos(),
        skills: vec![
            json!({"id": "o/n:old", "directory": "old", "trashedAt": old_stamp, "trashedDirectory": "b2xk-1"}),
            json!({"id": "o/n:new", "directory": "new", "trashedAt": new_stamp, "trashedDirectory": "bmv3-2"}),
            json!({"id": "o/n:live", "directory": "live"}),
        ],
    };
    save_registry(&registry).unwrap();
    purge_expired_trash();
    let after = read_registry();
    assert_eq!(after.skills.len(), 2);
    assert!(after
        .skills
        .iter()
        .all(|s| s.get("directory").and_then(Value::as_str) != Some("old")));
    assert!(!old_trash.exists());
}

// ===== 只读来源与删除保护（本仓库新增语义） =====

#[test]
fn bundled_creator_skill_is_readonly_everywhere() {
    let sandbox = Sandbox::new("bundled");
    let claude_skills = sandbox.home.path().join(".claude").join("skills");
    let codex_skills = sandbox.home.path().join(".codex").join("skills");
    write_skill(
        &claude_skills,
        crate::creator_skill::SKILL_ID,
        crate::creator_skill::SKILL_ID,
    );
    write_skill(
        &codex_skills,
        crate::creator_skill::SKILL_ID,
        crate::creator_skill::SKILL_ID,
    );

    assert_eq!(
        readonly_kind_for_dir(crate::creator_skill::SKILL_ID),
        Some(ReadonlyKind::Builtin)
    );
    // 删除被拒绝，磁盘文件原样保留。
    let error = delete_local_skill(crate::creator_skill::SKILL_ID, &[]).expect_err("must refuse");
    assert!(
        matches!(error, SkillError::Coded("readonly", _)),
        "got {error:?}"
    );
    assert!(claude_skills.join(crate::creator_skill::SKILL_ID).is_dir());
    assert!(codex_skills.join(crate::creator_skill::SKILL_ID).is_dir());
    // 导入同样拒绝（复制到 SSOT 会按同名覆盖引擎目录的原物）。
    let error = import_local_skill(crate::creator_skill::SKILL_ID, &[]).expect_err("must refuse");
    assert!(
        matches!(error, SkillError::Coded("readonly", _)),
        "got {error:?}"
    );
}

#[test]
fn system_and_plugin_sources_are_listed_readonly() {
    let sandbox = Sandbox::new("readonly-scan");
    let codex_home = sandbox.home.path().join(".codex");
    write_skill(
        &codex_home.join("skills").join(".system"),
        "sys-skill",
        "sys-skill",
    );
    let plugin_dir = codex_home
        .join("plugins")
        .join("cache")
        .join("market")
        .join("p1")
        .join("1.0.0")
        .join("skills");
    write_skill(&plugin_dir, "plugin-skill", "plugin-skill");

    let skills = list_installed_skills();
    let sys = skills
        .iter()
        .find(|s| js_string(s.get("directory")) == "sys-skill")
        .expect("system skill listed");
    assert_eq!(js_string(sys.get("sourceKind")), "system");
    assert_eq!(sys.get("readonly"), Some(&json!(true)));
    let plugin = skills
        .iter()
        .find(|s| js_string(s.get("directory")) == "plugin-skill")
        .expect("plugin skill listed");
    assert_eq!(js_string(plugin.get("sourceKind")), "plugin");
    assert_eq!(plugin.get("readonly"), Some(&json!(true)));

    for directory in ["sys-skill", "plugin-skill"] {
        let error = delete_local_skill(directory, &[]).expect_err("readonly source must refuse");
        assert!(
            matches!(error, SkillError::Coded("readonly", _)),
            "got {error:?}"
        );
        let error = import_local_skill(directory, &[]).expect_err("readonly source must refuse");
        assert!(
            matches!(error, SkillError::Coded("readonly", _)),
            "got {error:?}"
        );
    }
}

#[test]
fn local_skills_are_deletable_and_managed_ones_need_uninstall() {
    let sandbox = Sandbox::new("local-delete");
    let claude_skills = sandbox.home.path().join(".claude").join("skills");
    write_skill(&claude_skills, "plain", "plain");
    write_skill(
        &sandbox.home.path().join(".codex").join("skills"),
        "plain",
        "plain",
    );

    let skills = list_installed_skills();
    let plain = skills
        .iter()
        .find(|s| js_string(s.get("directory")) == "plain")
        .expect("local skill listed");
    assert_eq!(js_string(plain.get("sourceKind")), "local");
    assert_eq!(plain.get("readonly"), Some(&json!(false)));
    assert!(scan_target_skill("plain", "codex"));

    let result = delete_local_skill("plain", &["codex".to_string()]).expect("delete");
    let results = result.get("targetResults").unwrap().as_array().unwrap();
    assert_eq!(results[0].get("ok"), Some(&json!(true)));
    assert!(!scan_target_skill("plain", "codex"));
    assert!(
        scan_target_skill("plain", "claude"),
        "claude copy untouched"
    );

    // 受管条目走卸载，不走 delete_local。
    let store_managed = managed_skill_path("plain").unwrap();
    fs::create_dir_all(&store_managed).unwrap();
    fs::write(store_managed.join("SKILL.md"), "---\nname: plain\n---\n").unwrap();
    let mut registry = read_registry();
    registry.skills.push(json!({
        "id": "local:plain",
        "key": "local:plain",
        "directory": "plain",
        "name": "plain",
        "targets": ["claude"],
    }));
    save_registry(&registry).unwrap();
    let error = delete_local_skill("plain", &[]).expect_err("managed refuses");
    assert!(
        matches!(error, SkillError::Coded("conflict", _)),
        "got {error:?}"
    );
}

#[test]
fn read_skill_content_reads_engine_copy_and_rejects_traversal() {
    let sandbox = Sandbox::new("content");
    let claude_skills = sandbox.home.path().join(".claude").join("skills");
    write_skill(&claude_skills, "plain", "plain");
    let payload = read_skill_content("plain").expect("content");
    assert!(js_string(payload.get("markdown")).contains("name: plain"));
    assert_eq!(payload.get("truncated"), Some(&json!(false)));
    // 绝对路径 / 穿越一律拒绝。
    let error = read_skill_content("../plain").expect_err("traversal");
    assert!(
        matches!(error, SkillError::Coded("invalid_input", _)),
        "got {error:?}"
    );
    let error = read_skill_content("/etc/passwd").expect_err("absolute");
    assert!(
        matches!(error, SkillError::Coded("invalid_input", _)),
        "got {error:?}"
    );
    let error = read_skill_content("missing").expect_err("missing");
    assert!(
        matches!(error, SkillError::Coded("not_found", _)),
        "got {error:?}"
    );
}

/// 阶段 2 验收等价用例（全部临时目录）：导入 → 同步两个引擎 → 移除一个副本
/// → 卸载 → 恢复；用户自己的本地来源目录全程不受损。
#[test]
fn local_lifecycle_import_sync_remove_uninstall_restore() {
    let sandbox = Sandbox::new("lifecycle");
    let claude_skills = sandbox.home.path().join(".claude").join("skills");
    write_skill(&claude_skills, "demo", "demo");

    // 导入并同步到两个引擎；claude 侧保留用户自己的目录（不进受管副本）。
    let imported =
        import_local_skill("demo", &["claude".to_string(), "codex".to_string()]).expect("import");
    let id = js_string(imported.get("skill").and_then(|skill| skill.get("id")));
    assert_eq!(id, "local:demo");
    assert_eq!(classify_target_skill("demo", "claude"), "synced");
    assert_eq!(classify_target_skill("demo", "codex"), "synced");
    assert!(managed_skill_path("demo").unwrap().is_dir());
    assert!(!is_symlink(&claude_skills.join("demo")));

    // 移除 codex 副本：codex 摘掉，claude 的用户目录不受影响。
    let updated = set_skill_targets(&id, &["claude".to_string()]).expect("set targets");
    let results = updated.get("targetResults").unwrap().as_array().unwrap();
    assert!(
        results
            .iter()
            .all(|result| result.get("ok") == Some(&json!(true))),
        "got {results:?}"
    );
    assert_eq!(classify_target_skill("demo", "codex"), "off");
    assert_eq!(classify_target_skill("demo", "claude"), "synced");

    // 卸载：应用创建的副本（codex）被移除，托管原件进回收站；用户本地副本保留。
    let uninstalled = uninstall_skill(&id).expect("uninstall");
    assert_eq!(uninstalled.get("trashed"), Some(&json!(true)));
    assert_eq!(classify_target_skill("demo", "codex"), "off");
    assert!(!managed_skill_path("demo").unwrap().exists());
    assert!(claude_skills.join("demo").join("SKILL.md").is_file());
    // 卸载结果逐目标上报：受保护的用户副本不算失败。
    let removal_results = uninstalled
        .get("targetResults")
        .unwrap()
        .as_array()
        .unwrap();
    assert!(
        removal_results
            .iter()
            .all(|result| result.get("ok") == Some(&json!(true))),
        "got {removal_results:?}"
    );

    // 恢复：按卸载前记录的目标（claude）重建；它指向用户自己的目录，保持原样。
    let restored = restore_skill(&id).expect("restore");
    assert_eq!(
        js_string(restored.get("skill").and_then(|skill| skill.get("managed"))),
        "true"
    );
    assert!(managed_skill_path("demo").unwrap().is_dir());
    assert_eq!(classify_target_skill("demo", "claude"), "synced");
    assert_eq!(classify_target_skill("demo", "codex"), "off");
    assert!(claude_skills.join("demo").join("SKILL.md").is_file());
}

fn managed_with_codex(directory: &str) -> PathBuf {
    let managed = write_skill(&ssot_dir(), directory, "test");
    // Both install paths record the baseline used to identify a fallback
    // copy when a long Windows path prevents creation of a directory link.
    let content_hash = complete_directory_hash(&managed).expect("complete managed skill");
    save_registry(&Registry {
        repos: default_repos(),
        skills: vec![json!({
            "id": "test",
            "directory": directory,
            "targets": ["codex"],
            "contentHash": content_hash
        })],
    })
    .unwrap();
    sync_skill_to_target(directory, "codex", TargetOwner::default()).unwrap();
    managed
}

#[test]
fn trash_creation_failure_preserves_managed_copy_and_target() {
    let _sandbox = Sandbox::new("blocked-trash");
    let managed = managed_with_codex("blocked");
    fs::write(trash_dir(), "blocker").unwrap();
    let before = fs::read(registry_path()).unwrap();
    assert!(uninstall_skill("test").is_err());
    assert_eq!(classify_target_skill("blocked", "codex"), "synced");
    assert!(managed.join("SKILL.md").is_file());
    assert_eq!(fs::read(registry_path()).unwrap(), before);
    assert_eq!(fs::read_to_string(trash_dir()).unwrap(), "blocker");
}

#[test]
fn long_managed_name_can_be_trashed_and_restored_with_targets() {
    let _sandbox = Sandbox::new("long-trash");
    let directory = "x".repeat(220);
    let managed = managed_with_codex(&directory);
    let contents = fs::read(managed.join("SKILL.md")).unwrap();
    let result = uninstall_skill("test").unwrap();
    assert_eq!(result["trashed"], true);
    assert_eq!(classify_target_skill(&directory, "codex"), "off");
    let entry = read_registry().skills.remove(0);
    let trash = trash_dir().join(entry["trashedDirectory"].as_str().unwrap());
    assert_eq!(fs::read(trash.join("SKILL.md")).unwrap(), contents);
    restore_skill("test").unwrap();
    assert_eq!(fs::read(managed.join("SKILL.md")).unwrap(), contents);
    assert_eq!(classify_target_skill(&directory, "codex"), "synced");
    assert!(!trash.exists());
}

#[test]
fn long_managed_name_roundtrips_with_a_physical_target_copy() {
    let sandbox = Sandbox::new("long-copy");
    let directory = "y".repeat(220);
    let managed = managed_with_codex(&directory);
    let target = sandbox.home.path().join(".codex/skills").join(&directory);
    // Exercise the copy fallback even on hosts where directory links work.
    if is_symlink(&target) {
        remove_path(&target);
        copy_dir(&managed, &target).unwrap();
    }
    assert!(!is_symlink(&target));
    let contents = fs::read(target.join("SKILL.md")).unwrap();
    uninstall_skill("test").unwrap();
    assert_eq!(classify_target_skill(&directory, "codex"), "off");
    restore_skill("test").unwrap();
    assert_eq!(fs::read(target.join("SKILL.md")).unwrap(), contents);
}

#[test]
fn unverified_legacy_copy_is_kept_even_when_its_contents_match() {
    let sandbox = Sandbox::new("legacy-copy");
    let managed = write_skill(&ssot_dir(), "demo", "test");
    let target = write_skill(&sandbox.home.path().join(".codex/skills"), "demo", "test");
    assert_eq!(hash_directory(&managed), hash_directory(&target));
    save_registry(&Registry {
        repos: default_repos(),
        skills: vec![json!({"id":"test","directory":"demo","targets":["codex"]})],
    })
    .unwrap();
    let result = uninstall_skill("test").unwrap();
    let codex = result["targetResults"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["target"] == "codex")
        .unwrap();
    assert_eq!(codex["kept"], true);
    assert!(target.join("SKILL.md").is_file());
}

#[test]
fn restore_accepts_a_legacy_trash_name() {
    let _sandbox = Sandbox::new("legacy-trash");
    let trash = write_skill(&trash_dir(), "b2xk-1", "old");
    save_registry(&Registry {
        repos: default_repos(),
        skills: vec![
            json!({"id":"test","directory":"old","trashedAt":now_ms(),"trashedDirectory":"b2xk-1"}),
        ],
    })
    .unwrap();
    restore_skill("test").unwrap();
    assert!(!trash.exists());
    assert!(managed_skill_path("old")
        .unwrap()
        .join("SKILL.md")
        .is_file());
}

#[test]
fn registry_failure_rolls_back_trash_before_unlinking_targets() {
    let _sandbox = Sandbox::new("failed-uninstall");
    let managed = managed_with_codex("rollback");
    let before = fs::read(registry_path()).unwrap();
    let failure = uninstall_with_registry("test", |pending| {
        assert!(!managed.exists());
        assert!(pending.skills[0].get("trashedDirectory").is_some());
        Err(SkillError::other("registry blocked"))
    });
    assert!(failure
        .unwrap_err()
        .to_string()
        .contains("registry blocked"));
    assert_eq!(classify_target_skill("rollback", "codex"), "synced");
    assert!(managed.join("SKILL.md").is_file());
    assert_eq!(fs::read(registry_path()).unwrap(), before);
    assert_eq!(fs::read_dir(trash_dir()).unwrap().count(), 0);
}

#[test]
fn publishing_a_registry_leaves_the_old_snapshot_intact() {
    let store = TestDir::new("registry-snapshot");
    let _env = EnvGuard::new(&[("CCGUI_SKILLS_HUB_HOME", store.path())]);
    let mut registry = Registry {
        repos: vec![],
        skills: vec![json!({"id": "before"})],
    };
    save_registry(&registry).unwrap();
    let previous = store.path().join("previous.json");
    fs::hard_link(registry_path(), &previous).unwrap();
    let before = fs::read(&previous).unwrap();
    registry.skills.clear();
    save_registry(&registry).unwrap();
    assert_eq!(fs::read(previous).unwrap(), before);
    let committed = fs::read_to_string(registry_path()).unwrap();
    assert!(committed.ends_with('\n'));
    assert_eq!(
        serde_json::from_str::<Value>(&committed).unwrap()["skills"],
        json!([])
    );
}

#[test]
fn failed_registry_read_cannot_replace_unreadable_records_with_defaults() {
    let _sandbox = Sandbox::new("registry-unreadable");
    fs::write(registry_path(), "not valid json").unwrap();
    assert!(add_repo(&json!({"owner":"org","name":"repo"})).is_err());
    assert_eq!(
        fs::read_to_string(registry_path()).unwrap(),
        "not valid json"
    );
}
