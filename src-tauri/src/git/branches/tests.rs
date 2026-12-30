use super::super::git_status_blocking;
use super::super::tests::{commit_file, Scratch};
use super::*;

#[test]
fn branches_list_locals_then_remote_tracking_skipping_origin_head() {
    let scratch = Scratch::new();
    let origin_path = scratch.0.join("origin");
    let origin = Repository::init(&origin_path).unwrap();
    commit_file(&origin, "a.txt", "a\n");
    let head = origin.head().unwrap().peel_to_commit().unwrap();
    origin.branch("v1.0.9", &head, false).unwrap();

    let local_path = scratch.0.join("local");
    let local = Repository::clone(origin_path.to_str().unwrap(), &local_path).unwrap();
    // A fetched remote HEAD alias: a symbolic ref with no target of its
    // own must not surface as a dead picker row.
    let remote_head = format!(
        "refs/remotes/origin/{}",
        origin.head().unwrap().shorthand().unwrap()
    );
    local
        .reference_symbolic("refs/remotes/origin/HEAD", &remote_head, true, "test")
        .unwrap();

    let branches = git_branches_blocking(local_path.to_str().unwrap()).unwrap();
    let names: Vec<&str> = branches.iter().map(|b| b.name.as_str()).collect();
    assert!(names.contains(&"origin/v1.0.9"), "names={names:?}");
    assert!(!names.contains(&"origin/HEAD"), "names={names:?}");
    let local_count = branches.iter().filter(|b| !b.is_remote).count();
    assert!(local_count > 0, "names={names:?}");
    assert!(
        branches[..local_count].iter().all(|b| !b.is_remote),
        "locals must come first: {names:?}"
    );
    assert!(
        branches[local_count..].iter().all(|b| b.is_remote),
        "names={names:?}"
    );
}

#[test]
fn checkout_remote_branch_creates_local_tracking_branch() {
    let scratch = Scratch::new();
    let origin_path = scratch.0.join("origin");
    let origin = Repository::init(&origin_path).unwrap();
    commit_file(&origin, "a.txt", "a\n");
    let head = origin.head().unwrap().peel_to_commit().unwrap();
    origin.branch("v1.0.9", &head, false).unwrap();

    let local_path = scratch.0.join("local");
    let local = Repository::clone(origin_path.to_str().unwrap(), &local_path).unwrap();

    git_checkout_blocking(local_path.to_str().unwrap(), "origin/v1.0.9").unwrap();

    let head_ref = local.head().unwrap();
    assert_eq!(head_ref.shorthand(), Some("v1.0.9"));
    assert_eq!(head_ref.target(), Some(head.id()));
    let branch = local
        .find_branch("v1.0.9", git2::BranchType::Local)
        .unwrap();
    assert_eq!(
        branch.upstream().unwrap().name().unwrap(),
        Some("origin/v1.0.9")
    );
    // Tracking makes ahead/behind visible (0/0) instead of hidden.
    let status = git_status_blocking(local_path.to_str().unwrap()).unwrap();
    assert_eq!(
        (status.ahead, status.behind),
        (Some(0), Some(0)),
        "{status:?}"
    );
}

#[test]
fn checkout_remote_branch_keeps_existing_local_branch() {
    let scratch = Scratch::new();
    let origin_path = scratch.0.join("origin");
    let origin = Repository::init(&origin_path).unwrap();
    commit_file(&origin, "a.txt", "a\n");
    let base = origin.head().unwrap().peel_to_commit().unwrap();
    origin.branch("feature", &base, false).unwrap();

    let local_path = scratch.0.join("local");
    let local = Repository::clone(origin_path.to_str().unwrap(), &local_path).unwrap();
    // Local `feature` carries a commit the remote does not have: checking
    // out `origin/feature` must switch to it, never reset it to the tip.
    local
        .branch(
            "feature",
            &local.head().unwrap().peel_to_commit().unwrap(),
            false,
        )
        .unwrap();
    local.set_head("refs/heads/feature").unwrap();
    commit_file(&local, "local.txt", "local\n");
    let local_tip = local.head().unwrap().target().unwrap();
    assert_ne!(local_tip, base.id());

    git_checkout_blocking(local_path.to_str().unwrap(), "origin/feature").unwrap();

    assert_eq!(local.head().unwrap().target(), Some(local_tip));
    assert!(local_path.join("local.txt").exists());
    // Only switched: no upstream was invented for the existing branch.
    let branch = local
        .find_branch("feature", git2::BranchType::Local)
        .unwrap();
    assert!(branch.upstream().is_err());
}
