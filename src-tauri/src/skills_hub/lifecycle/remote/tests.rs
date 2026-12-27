use super::*;
use crate::skills_hub::tests::TestDir;

async fn stage_install(
    temp: &Path,
    dest: &Path,
    download: impl std::future::Future<Output = SkillResult<()>>,
) -> SkillResult<()> {
    let _staging = stage_download(temp, download).await?;
    promote_install(temp, dest, || Ok(()))
}

#[test]
fn nested_request_keeps_flat_install_name_and_checks_directory_ownership() {
    let mut input = json!({"repoOwner":"org","repoName":"repo","directory":"collection/demo"});
    let source = RemoteSource::parse(&input).unwrap();
    assert_eq!(source.repo_branch, "main");
    assert_eq!(source.source_dir, "collection/demo");
    assert_eq!(source.install_name, "demo");
    let mut registry = Registry {
        repos: vec![],
        skills: vec![json!({"repoOwner":"ORG","repoName":"Repo","directory":"Demo"})],
    };
    source.check_owner(&registry).unwrap();
    registry.skills[0]["repoOwner"] = json!("other");
    assert!(matches!(
        source.check_owner(&registry),
        Err(SkillError::Coded("stale_install", _))
    ));

    input["directory"] = json!("../demo");
    assert!(matches!(
        RemoteSource::parse(&input),
        Err(SkillError::Coded("invalid_input", _))
    ));
}

#[test]
fn an_edited_install_requires_explicit_overwrite() {
    let temp = TestDir::new("overwrite");
    let marker = temp.path().join("SKILL.md");
    fs::write(&marker, "original").unwrap();
    let registry = Registry {
        repos: vec![],
        skills: vec![json!({"directory":"Demo","contentHash":hash_directory(temp.path())})],
    };
    check_local_changes(&registry, "demo", temp.path(), false).unwrap();
    let legacy = Registry {
        repos: vec![],
        skills: vec![json!({"directory":"Demo"})],
    };
    assert!(matches!(
        check_local_changes(&legacy, "demo", temp.path(), false),
        Err(SkillError::Coded("conflict", _))
    ));
    fs::write(&marker, "edited").unwrap();
    assert!(matches!(
        check_local_changes(&registry, "demo", temp.path(), false),
        Err(SkillError::Coded("conflict", _))
    ));
    check_local_changes(&registry, "demo", temp.path(), true).unwrap();
    assert_eq!(fs::read_to_string(marker).unwrap(), "edited");
}

#[tokio::test]
async fn failed_transfer_discards_staging_but_not_the_previous_install() {
    let root = TestDir::new("transfer");
    let stage = root.path().join("stage");
    let dest = root.path().join("managed");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("SKILL.md"), "v1").unwrap();
    let error = stage_install(&stage, &dest, async {
        fs::write(stage.join("SKILL.md"), "partial")?;
        Err(SkillError::other("interrupted"))
    })
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), "interrupted");
    assert!(!stage.exists());
    assert_eq!(fs::read_to_string(dest.join("SKILL.md")).unwrap(), "v1");

    stage_install(&stage, &dest, async {
        fs::write(stage.join("SKILL.md"), "v2")?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(!stage.exists());
    assert_eq!(fs::read_to_string(dest.join("SKILL.md")).unwrap(), "v2");
}

#[test]
fn reinstall_replaces_old_id_or_directory_but_keeps_other_entries() {
    let other = json!({"id":"other", "directory":"other"});
    let mut registry = Registry {
        repos: vec![],
        skills: vec![
            other.clone(),
            json!({"id":"old", "directory":"Demo"}),
            json!({"id":"new", "directory":"previous"}),
        ],
    };
    let installed = json!({"id":"new", "directory":"demo"});
    for _ in 0..2 {
        replace_record(&mut registry, "new", "demo", installed.as_object().unwrap());
    }
    assert_eq!(registry.skills, vec![other, installed]);
}

#[tokio::test]
async fn promotion_failure_restores_the_previous_skill() {
    let root = TestDir::new("failed-promotion");
    let stage = root.path().join("stage");
    let dest = root.path().join("managed");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("SKILL.md"), "v1").unwrap();
    let result = stage_install(&stage, &dest, async {
        // A successful transfer can still lose the staged directory before rename.
        fs::remove_dir(&stage)?;
        Ok(())
    })
    .await;
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(dest.join("SKILL.md")).unwrap(), "v1");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn cancelling_a_transfer_releases_its_partial_download() {
    let root = TestDir::new("cancel");
    let stage = root.path().join("stage");
    let dest = root.path().join("managed");
    let mut transfer = Box::pin(stage_install(&stage, &dest, async {
        fs::write(stage.join("SKILL.md"), "partial")?;
        std::future::pending().await
    }));
    tokio::select! {
        biased;
        _ = &mut transfer => panic!("transfer settled before cancellation"),
        _ = std::future::ready(()) => {}
    }
    assert!(stage.join("SKILL.md").exists());
    drop(transfer);
    assert!(!stage.exists());
    assert!(!dest.exists());
}

#[tokio::test]
async fn long_install_names_fit_during_staging_and_backup() {
    let root = TestDir::new("long-name");
    let name = "s".repeat(220);
    let dest = root.path().join(&name);
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("SKILL.md"), "v1").unwrap();
    let temp = root.path().join(staging_name());
    stage_install(&temp, &dest, async {
        fs::write(temp.join("SKILL.md"), "v2")?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(fs::read_to_string(dest.join("SKILL.md")).unwrap(), "v2");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

fn pending_install(name: &str, force: bool) -> (PendingInstall, std::path::PathBuf) {
    let source = RemoteSource::parse(&json!({
        "directory": name, "repoOwner": "org", "repoName": "repo"
    }))
    .unwrap();
    let pending = PendingInstall::begin(source, force).unwrap();
    let temp = tmp_dir().join(staging_name());
    fs::create_dir_all(&temp).unwrap();
    fs::write(temp.join("SKILL.md"), "downloaded").unwrap();
    (pending, temp)
}

#[test]
fn overlapping_downloads_preserve_both_records_and_repository_edits() {
    let _sandbox = crate::skills_hub::tests::Sandbox::new("parallel-installs");
    let (a, first) = pending_install("a", false);
    let (b, second) = pending_install("b", false);
    crate::skills_hub::repos::add_repo(&json!({"owner": "added", "name": "pending"})).unwrap();
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            start.wait();
            b.commit(&second, &Value::Null, &[], &[]).unwrap();
        });
        start.wait();
        a.commit(&first, &Value::Null, &[], &[]).unwrap();
    });
    let current = read_registry();
    assert!(current.repos.iter().any(|r| r["owner"] == "added"));
    for name in ["a", "b"] {
        let dest = managed_skill_path(name).unwrap();
        let record = current
            .skills
            .iter()
            .find(|item| item["directory"] == name)
            .unwrap();
        assert_eq!(record["contentHash"], hash_directory(&dest));
        assert_eq!(
            fs::read_to_string(dest.join("SKILL.md")).unwrap(),
            "downloaded"
        );
    }
}

#[test]
fn same_directory_install_detects_a_new_owner_and_preserves_the_winner() {
    let _sandbox = crate::skills_hub::tests::Sandbox::new("install-owner");
    let (first, first_temp) = pending_install("demo", false);
    let (mut second, second_temp) = pending_install("demo", true);
    second.source.repo_owner = "other".into();
    second.commit(&second_temp, &Value::Null, &[], &[]).unwrap();
    fs::write(first_temp.join("SKILL.md"), "stale install").unwrap();
    assert!(matches!(
        first.commit(&first_temp, &Value::Null, &[], &[]),
        Err(SkillError::Coded("stale_install", _))
    ));
    let entries = read_registry().skills;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["repoOwner"], "other");
    let marker = managed_skill_path("demo").unwrap().join("SKILL.md");
    assert_eq!(fs::read_to_string(marker).unwrap(), "downloaded");
}

#[test]
fn pending_update_cannot_undo_an_uninstall_or_overwrite_a_local_edit() {
    let _sandbox = crate::skills_hub::tests::Sandbox::new("install-conflict");
    let (pending, temp) = pending_install("demo", false);
    pending.commit(&temp, &Value::Null, &[], &[]).unwrap();
    let (pending, temp) = pending_install("demo", true);
    let marker = managed_skill_path("demo").unwrap().join("SKILL.md");
    fs::write(&marker, "edited after confirmation").unwrap();
    assert!(matches!(
        pending.commit(&temp, &Value::Null, &[], &[]),
        Err(SkillError::Coded("stale_install", _))
    ));
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        "edited after confirmation"
    );

    let (pending, temp) = pending_install("demo", true);
    crate::skills_hub::lifecycle::uninstall_skill("org/repo:demo").unwrap();
    let after = fs::read(registry_path()).unwrap();
    assert!(matches!(
        pending.commit(&temp, &Value::Null, &[], &[]),
        Err(SkillError::Coded("stale_install", _))
    ));
    assert_eq!(fs::read(registry_path()).unwrap(), after);
    assert!(!marker.exists());
}

#[test]
fn registry_failure_restores_the_old_install_or_removes_a_new_one() {
    let root = TestDir::new("install-rollback");
    for previous in [false, true] {
        let stage = root.path().join("stage");
        let dest = root.path().join("managed");
        if previous {
            fs::create_dir(&dest).unwrap();
            fs::write(dest.join("SKILL.md"), "v1").unwrap();
        }
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("SKILL.md"), "v2").unwrap();
        let error = promote_install(&stage, &dest, || {
            assert_eq!(fs::read_to_string(dest.join("SKILL.md")).unwrap(), "v2");
            Err(SkillError::other("registry blocked"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "registry blocked");
        assert_eq!(dest.exists(), previous);
        if previous {
            assert_eq!(fs::read_to_string(dest.join("SKILL.md")).unwrap(), "v1");
        }
        assert_eq!(fs::read_to_string(stage.join("SKILL.md")).unwrap(), "v2");
        fs::remove_dir_all(stage).unwrap();
    }
}

#[test]
fn force_cannot_claim_unregistered_or_grouped_managed_directories() {
    let _sandbox = crate::skills_hub::tests::Sandbox::new("unowned-directory");
    let dest = managed_skill_path("group").unwrap();
    fs::create_dir_all(dest.join("child")).unwrap();
    fs::write(dest.join("child/SKILL.md"), "local content").unwrap();
    let source = || {
        RemoteSource::parse(&json!({
            "directory": "collection/group", "repoOwner": "org", "repoName": "repo"
        }))
        .unwrap()
    };
    for force in [false, true] {
        assert!(matches!(
            PendingInstall::begin(source(), force),
            Err(SkillError::Coded("stale_install", _))
        ));
    }
    save_registry(&Registry {
        repos: vec![],
        skills: vec![json!({"directory":"Group/child","id":"local:Group/child"})],
    })
    .unwrap();
    assert!(matches!(
        source().check_owner(&read_registry()),
        Err(SkillError::Coded("stale_install", _))
    ));
    assert_eq!(
        fs::read_to_string(dest.join("child/SKILL.md")).unwrap(),
        "local content"
    );
}

#[test]
fn remote_install_cannot_replace_an_engine_group_or_an_unmanaged_skill() {
    let _sandbox = crate::skills_hub::tests::Sandbox::new("grouped-target");
    let root = target_dirs(target_by_id("claude").unwrap()).remove(0);
    for (name, local) in [("group", "group/child"), ("single", "single")] {
        let (pending, temp) = pending_install(name, true);
        fs::create_dir_all(root.join(local)).unwrap();
        let marker = root.join(local).join("SKILL.md");
        fs::write(&marker, "local content").unwrap();
        let result = pending.commit(&temp, &Value::Null, &["claude".into()], &[]);
        assert!(matches!(result, Err(SkillError::Coded("stale_install", _))));
        assert_eq!(fs::read_to_string(marker).unwrap(), "local content");
        assert!(!managed_skill_path(name).unwrap().exists());
        assert!(read_registry().skills.is_empty());
    }
}

#[test]
fn an_update_with_the_resolved_source_path_keeps_the_registered_alias() {
    let _sandbox = crate::skills_hub::tests::Sandbox::new("alias-update");
    let (mut first, first_temp) = pending_install("short-name", false);
    first.source.source_dir = "collection/resolved".into();
    first.commit(&first_temp, &Value::Null, &[], &[]).unwrap();
    let (update, temp) = pending_install("collection/resolved", false);
    assert_eq!(update.source.install_name, "short-name");
    fs::write(temp.join("SKILL.md"), "updated").unwrap();
    update.commit(&temp, &Value::Null, &[], &[]).unwrap();
    let alias = managed_skill_path("short-name").unwrap();
    assert_eq!(
        fs::read_to_string(alias.join("SKILL.md")).unwrap(),
        "updated"
    );
    assert!(!managed_skill_path("resolved").unwrap().exists());
    let entries = read_registry().skills;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["directory"], "short-name");
    assert_eq!(entries[0]["sourceDirectory"], "collection/resolved");
    let (mut changed, temp) = pending_install("short-name", true);
    changed.source.source_dir = "other/source".into();
    assert!(matches!(
        changed.commit(&temp, &Value::Null, &[], &[]),
        Err(SkillError::Coded("stale_install", _))
    ));
    assert_eq!(
        fs::read_to_string(alias.join("SKILL.md")).unwrap(),
        "updated"
    );
    assert_eq!(read_registry().skills, entries);
}

#[test]
fn upstream_gitignore_can_update_but_user_edits_require_confirmation() {
    let _sandbox = crate::skills_hub::tests::Sandbox::new("managed-gitignore");
    for content in ["first", "updated"] {
        let (install, temp) = pending_install("demo", false);
        fs::write(temp.join(".gitignore"), content).unwrap();
        install.commit(&temp, &Value::Null, &[], &[]).unwrap();
    }
    let source = managed_skill_path("demo").unwrap();
    let ignore = source.join(".gitignore");
    assert_eq!(fs::read_to_string(&ignore).unwrap(), "updated");
    fs::write(&ignore, "personal").unwrap();
    assert!(matches!(
        check_local_changes(&read_registry(), "demo", &source, false),
        Err(SkillError::Coded("conflict", _))
    ));
    assert_eq!(fs::read_to_string(&ignore).unwrap(), "personal");
}

#[test]
fn git_data_in_the_managed_source_blocks_updates_even_with_force() {
    let _sandbox = crate::skills_hub::tests::Sandbox::new("managed-ignored");
    let targets = ["claude".to_string()];
    let (install, stage) = pending_install("demo", false);
    install.commit(&stage, &Value::Null, &targets, &[]).unwrap();
    let source = managed_skill_path("demo").unwrap();
    let target = target_dirs(target_by_id("claude").unwrap())
        .remove(0)
        .join("demo");
    let edit = if is_symlink(&target) {
        &target
    } else {
        &source
    };
    let original_registry = fs::read(registry_path()).unwrap();
    let original_hash = hash_directory(&source);
    fs::create_dir(edit.join(".git")).unwrap();
    fs::write(edit.join(".git/config"), "personal data").unwrap();
    assert_eq!(hash_directory(&source), original_hash);
    for force in [false, true] {
        let request = RemoteSource::parse(&json!({
            "directory": "demo", "repoOwner": "org", "repoName": "repo"
        }))
        .unwrap();
        assert!(matches!(
            PendingInstall::begin(request, force),
            Err(SkillError::Coded("stale_install", _))
        ));
    }
    assert_eq!(
        fs::read_to_string(source.join(".git/config")).unwrap(),
        "personal data"
    );
    assert_eq!(fs::read(registry_path()).unwrap(), original_registry);
}

#[test]
fn forced_download_cannot_discard_an_ignored_file_added_after_confirmation() {
    let _sandbox = crate::skills_hub::tests::Sandbox::new("managed-ignored-during");
    let (install, first) = pending_install("demo", false);
    install.commit(&first, &Value::Null, &[], &[]).unwrap();
    let source = managed_skill_path("demo").unwrap();
    let original_registry = fs::read(registry_path()).unwrap();
    let original_hash = hash_directory(&source);
    for force in [false, true] {
        let (update, next) = pending_install("demo", force);
        fs::write(next.join("SKILL.md"), "updated").unwrap();
        fs::write(source.join(".gitignore"), "local data").unwrap();
        assert_eq!(hash_directory(&source), original_hash);
        assert!(matches!(
            update.commit(&next, &Value::Null, &[], &[]),
            Err(SkillError::Coded("stale_install", _))
        ));
        assert_eq!(
            fs::read_to_string(source.join(".gitignore")).unwrap(),
            "local data"
        );
        assert_eq!(
            fs::read_to_string(source.join("SKILL.md")).unwrap(),
            "downloaded"
        );
        assert_eq!(fs::read(registry_path()).unwrap(), original_registry);
        fs::remove_file(source.join(".gitignore")).unwrap();
    }
}
