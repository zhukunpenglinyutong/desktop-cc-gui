use super::*;
use crate::skills_hub::tests::TestDir;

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
        Err(SkillError::Coded("conflict", _))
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
