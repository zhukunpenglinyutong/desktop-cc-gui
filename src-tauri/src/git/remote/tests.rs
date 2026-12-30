use super::super::tests::{commit_file, Scratch};
use super::*;

#[test]
fn add_dot_git_canonicalizes_bare_http_paths() {
    assert_eq!(
        add_dot_git("http://host:8000/owner/repo").as_deref(),
        Some("http://host:8000/owner/repo.git")
    );
    assert_eq!(
        add_dot_git("https://host/owner/repo/").as_deref(),
        Some("https://host/owner/repo.git")
    );
}

#[test]
fn add_dot_git_leaves_other_urls_untouched() {
    // Already canonical, non-http, scp-like, or not a repo path.
    for url in [
        "http://host/owner/repo.git",
        "git@host:owner/repo.git",
        "ssh://host/owner/repo",
        "http://host/repo",
        "http://host/owner/repo?x=1",
        "http://host/owner/repo#frag",
    ] {
        assert_eq!(add_dot_git(url), None, "should not rewrite {url}");
    }
}

#[test]
fn canonical_remote_url_rewrites_and_restores() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    repo.remote("origin", "http://host:8000/owner/repo")
        .unwrap();

    {
        let _guard = CanonicalRemoteUrl::new(&repo).unwrap();
        // The handle must observe the canonicalized URL for the fetch/push.
        let remote = repo.find_remote("origin").unwrap();
        assert_eq!(remote.url(), Some("http://host:8000/owner/repo.git"));
    } // guard drops here

    // Drop restores the user's configured URL verbatim.
    let remote = repo.find_remote("origin").unwrap();
    assert_eq!(remote.url(), Some("http://host:8000/owner/repo"));
}

/// Clone with the initial checkout skipped, pin `core.autocrlf=false`, then
/// check out. The CI Windows runner's global `core.autocrlf=true` otherwise
/// rewrites the LF blobs to CRLF during clone, so a never-touched file reads
/// dirty against its LF blob — which blocks the fast-forward that must
/// preserve unrelated local edits.
fn clone_lf(origin_url: &str, into: &Path) -> Repository {
    let mut builder = git2::build::RepoBuilder::new();
    // Empty CheckoutBuilder = GIT_CHECKOUT_NONE: no worktree bytes are
    // written until autocrlf is pinned off just below.
    builder.with_checkout(git2::build::CheckoutBuilder::new());
    let repo = builder.clone(origin_url, into).unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    repo
}

#[test]
fn pull_conflict_preserves_head_index_and_worktree() {
    for staged in [false, true] {
        let scratch = Scratch::new();
        let origin_path = scratch.0.join("origin");
        let origin = Repository::init(&origin_path).unwrap();
        commit_file(&origin, "shared.txt", "base\n");
        let local_path = scratch.0.join("local");
        let local = clone_lf(origin_path.to_str().unwrap(), &local_path);
        let old_head = local.head().unwrap().target().unwrap();
        std::fs::write(local_path.join("shared.txt"), "local\n").unwrap();
        if staged {
            let mut index = local.index().unwrap();
            index.add_path(Path::new("shared.txt")).unwrap();
            index.write().unwrap();
        }
        let old_index = local.index().unwrap().write_tree().unwrap();
        commit_file(&origin, "shared.txt", "remote\n");
        let error = git_pull_blocking(local_path.to_str().unwrap()).unwrap_err();
        assert_eq!(local.head().unwrap().target(), Some(old_head), "{error}");
        assert_eq!(local.index().unwrap().write_tree().unwrap(), old_index);
        assert_eq!(
            std::fs::read_to_string(local_path.join("shared.txt")).unwrap(),
            "local\n"
        );
        assert!(error.contains("shared.txt"), "{error}");
    }
}

/// HTTPS push/pull on stock macOS relies on `credential.helper
/// osxkeychain`, which lives in Apple's CLT system gitconfig — a path
/// libgit2 does not read on its own. `remote_config` must surface it.
#[cfg(target_os = "macos")]
#[test]
fn remote_config_resolves_apple_system_credential_helper() {
    let apple = Path::new("/Library/Developer/CommandLineTools/usr/share/git-core/gitconfig");
    if !apple.exists() || Path::new("/etc/gitconfig").exists() {
        // No Apple system config on this machine; nothing to resolve.
        return;
    }
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    let config = remote_config(&repo).unwrap();
    let helper = config
        .get_string("credential.helper")
        .expect("credential.helper from Apple's system gitconfig must be visible");
    assert!(!helper.trim().is_empty());
}

#[test]
fn pull_fast_forward_preserves_unrelated_local_changes() {
    let scratch = Scratch::new();
    let origin_path = scratch.0.join("origin");
    let origin = Repository::init(&origin_path).unwrap();
    commit_file(&origin, "shared.txt", "base\n");
    commit_file(&origin, "local.txt", "base\n");
    let local_path = scratch.0.join("local");
    let local = clone_lf(origin_path.to_str().unwrap(), &local_path);
    std::fs::write(local_path.join("local.txt"), "staged\n").unwrap();
    let mut index = local.index().unwrap();
    index.add_path(Path::new("local.txt")).unwrap();
    index.write().unwrap();
    let staged_blob = index.get_path(Path::new("local.txt"), 0).unwrap().id;
    std::fs::write(local_path.join("local.txt"), "unstaged\n").unwrap();
    std::fs::write(local_path.join("new.txt"), "untracked\n").unwrap();
    commit_file(&origin, "shared.txt", "remote\n");
    git_pull_blocking(local_path.to_str().unwrap()).unwrap();
    assert_eq!(
        local.head().unwrap().target(),
        origin.head().unwrap().target()
    );
    assert_eq!(
        std::fs::read_to_string(local_path.join("shared.txt")).unwrap(),
        "remote\n"
    );
    assert_eq!(
        std::fs::read_to_string(local_path.join("local.txt")).unwrap(),
        "unstaged\n"
    );
    assert_eq!(
        std::fs::read_to_string(local_path.join("new.txt")).unwrap(),
        "untracked\n"
    );
    assert_eq!(
        local
            .index()
            .unwrap()
            .get_path(Path::new("local.txt"), 0)
            .unwrap()
            .id,
        staged_blob
    );
    git_pull_blocking(local_path.to_str().unwrap()).unwrap();
}
